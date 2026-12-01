//! Rust source as the slop check reads it: every line split into code and comment text, and the
//! lines that are test code. A lexer and a brace matcher, not a parser: enough to tell a `dbg!` in
//! a string or comment from one in code, and a `#[cfg(test)]` item from production code.

/// One source line.
#[derive(Default)]
pub struct Line {
    /// The code with each string literal emptied to `""` and each char literal to `' '`.
    pub code: String,
    /// The text of the comments on this line, without their `//`, `/*` or `*/` markers.
    pub comment: String,
    /// The comment is documentation (`///`, `//!`, `/** */`, `/*! */`).
    pub doc: bool,
    /// The contents of the string literals that start on this line.
    pub strings: Vec<String>,
}

enum State {
    Code,
    Block {
        depth: usize,
        doc: bool,
    },
    /// A string literal; `raw` holds the number of `#` that close a raw string.
    Str {
        raw: Option<usize>,
        line: usize,
    },
}

pub fn lex(src: &str) -> Vec<Line> {
    let chars: Vec<char> = src.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let mut lines = vec![Line::default()];
    let mut state = State::Code;
    let mut i = 0;
    while let Some(c) = at(i) {
        let n = lines.len() - 1;
        if c == '\n' {
            lines.push(Line::default());
            i += 1;
            continue;
        }
        match &mut state {
            State::Code => {
                if c == '/' && at(i + 1) == Some('/') {
                    let end = chars[i..].iter().position(|&c| c == '\n').map_or(chars.len(), |p| i + p);
                    let text: String = chars[i + 2..end].iter().collect();
                    let doc = (text.starts_with('/') && !text.starts_with("//")) || text.starts_with('!');
                    let line = &mut lines[n];
                    line.doc |= doc;
                    line.comment.push_str(if doc { &text[1..] } else { &text });
                    i = end;
                } else if c == '/' && at(i + 1) == Some('*') {
                    let doc = (at(i + 2) == Some('*') && at(i + 3) != Some('/')) || at(i + 2) == Some('!');
                    state = State::Block { depth: 1, doc };
                    i += 2;
                } else if let Some((len, hashes)) = raw_string_start(&chars, i) {
                    lines[n].code.push('"');
                    lines[n].strings.push(String::new());
                    state = State::Str { raw: Some(hashes), line: n };
                    i += len;
                } else if c == '"' {
                    lines[n].code.push('"');
                    lines[n].strings.push(String::new());
                    state = State::Str { raw: None, line: n };
                    i += 1;
                } else if let Some(len) = char_literal_len(&chars, i) {
                    lines[n].code.push_str("' '");
                    i += len;
                } else {
                    lines[n].code.push(c);
                    i += 1;
                }
            }
            State::Block { depth, doc } => {
                lines[n].doc |= *doc;
                if c == '*' && at(i + 1) == Some('/') {
                    *depth -= 1;
                    if *depth == 0 {
                        state = State::Code;
                    }
                    i += 2;
                } else if c == '/' && at(i + 1) == Some('*') {
                    *depth += 1;
                    i += 2;
                } else {
                    lines[n].comment.push(c);
                    i += 1;
                }
            }
            State::Str { raw, line } => {
                let line = *line;
                let closes = match raw {
                    None => c == '"',
                    Some(h) => c == '"' && (1..=*h).all(|k| at(i + k) == Some('#')),
                };
                if closes {
                    lines[n].code.push('"');
                    i += 1 + raw.unwrap_or(0);
                    state = State::Code;
                } else {
                    let escaped = raw.is_none() && c == '\\' && at(i + 1).is_some_and(|e| e != '\n');
                    let len = if escaped { 2 } else { 1 };
                    if let Some(s) = lines[line].strings.last_mut() {
                        s.extend(&chars[i..(i + len).min(chars.len())]);
                    }
                    i += len;
                }
            }
        }
    }
    lines
}

/// The length of a raw string's opening (`r"`, `br#"`, `cr##"`) at `i`, and its number of `#`.
fn raw_string_start(chars: &[char], i: usize) -> Option<(usize, usize)> {
    if i > 0 && is_ident(chars[i - 1]) {
        return None;
    }
    let r = if matches!(chars[i], 'b' | 'c') { i + 1 } else { i };
    if chars.get(r) != Some(&'r') {
        return None;
    }
    let hashes = chars[r + 1..].iter().take_while(|&&c| c == '#').count();
    (chars.get(r + 1 + hashes) == Some(&'"')).then_some((r + 2 + hashes - i, hashes))
}

/// The length of a char literal at `i` (`'a'`, `'\n'`, `'\u{1F600}'`); `None` for a lifetime.
fn char_literal_len(chars: &[char], i: usize) -> Option<usize> {
    if chars[i] != '\'' {
        return None;
    }
    match chars.get(i + 1) {
        Some('\\') => chars.get(i + 3..)?.iter().take(10).position(|&c| c == '\'').map(|p| p + 4),
        Some(&c) if c != '\'' && chars.get(i + 2) == Some(&'\'') => Some(3),
        _ => None,
    }
}

pub fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A `mod name;` declaration: where its file is and whether only tests compile it.
pub struct ModDecl {
    pub name: String,
    /// The `#[path = "..."]` value, relative to the declaring file's directory.
    pub path: Option<String>,
    pub test: bool,
}

/// A `#[test]` function: its lines (attributes included) and its body's code.
pub struct TestFn {
    pub first: usize,
    pub last: usize,
    pub fn_line: usize,
    pub body: String,
}

/// Which lines of a lexed file are test code, its module declarations and its test functions.
pub struct Regions {
    pub test: Vec<bool>,
    pub mods: Vec<ModDecl>,
    pub test_fns: Vec<TestFn>,
}

pub fn regions(lines: &[Line]) -> Regions {
    let toks: Vec<(char, usize)> = lines.iter().enumerate().flat_map(|(n, l)| l.code.chars().chain(['\n']).map(move |c| (c, n))).collect();
    let mut out = Regions { test: vec![false; lines.len()], mods: Vec::new(), test_fns: Vec::new() };
    let mut attrs: Vec<(String, usize)> = Vec::new();
    let (mut item_start, mut seen_code) = (true, false);
    let mut i = 0;
    while let Some(&(c, line)) = toks.get(i) {
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let inner = toks.get(i + 1).is_some_and(|t| t.0 == '!');
        let open = i + 1 + usize::from(inner);
        if c == '#' && toks.get(open).is_some_and(|t| t.0 == '[') {
            let close = matching_close(&toks, open);
            let text: String = toks[open + 1..close].iter().map(|t| t.0).filter(|c| !c.is_whitespace()).collect();
            if !inner {
                attrs.push((text, line));
            } else if !seen_code && is_test_attr(&text) {
                out.test.fill(true);
            }
            i = close + 1;
            continue;
        }
        if !attrs.is_empty() || (item_start && toks[i..].iter().take(4).map(|t| t.0).collect::<String>().starts_with(['m', 'p'])) {
            let end = item_end(&toks, i);
            let item: String = toks[i..=end].iter().map(|t| t.0).collect();
            let first = attrs.first().map_or(line, |a| a.1);
            let last = toks[end].1;
            let test = attrs.iter().any(|(a, _)| is_test_attr(a));
            if test {
                out.test[first..=last].fill(true);
            }
            if let Some(name) = mod_decl(&item) {
                let path = attrs.iter().find(|(a, _)| a.starts_with("path=")).and_then(|(_, l)| lines[*l].strings.first().cloned());
                out.mods.push(ModDecl { name, path, test: test || out.test[line] });
            }
            if attrs.iter().any(|(a, _)| is_test_fn_attr(a))
                && let Some(open) = item.find('{')
                && item[..open].split_whitespace().any(|w| w == "fn")
            {
                let body = item[open + 1..item.rfind('}').unwrap_or(item.len())].to_string();
                out.test_fns.push(TestFn { first, last, fn_line: line, body });
            }
            attrs.clear();
        }
        seen_code = true;
        item_start = matches!(c, ';' | '{' | '}');
        i += 1;
    }
    out
}

/// The index of the `]` that closes the `[` at `open` (the last token when unclosed).
fn matching_close(toks: &[(char, usize)], open: usize) -> usize {
    let mut depth = 0;
    for (j, &(c, _)) in toks.iter().enumerate().skip(open) {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return j;
                }
            }
            _ => {}
        }
    }
    toks.len() - 1
}

const ITEM_KEYWORDS: &[&str] =
    &["fn", "impl", "mod", "struct", "enum", "trait", "use", "type", "const", "static", "unsafe", "async", "extern", "let", "union", "macro_rules!"];

/// The last token of the item, statement, field or arm that starts at `start`: its `;`, its
/// outermost `}`, a `,` that ends a field or arm, or the token before its enclosing block closes.
fn item_end(toks: &[(char, usize)], start: usize) -> usize {
    let head: String = toks[start..].iter().take(40).map(|t| t.0).collect();
    let first_word = strip_vis(&head).split(|c: char| c.is_whitespace() || c == '(').next();
    let comma_ends = !first_word.is_some_and(|w| ITEM_KEYWORDS.contains(&w));
    let (mut parens, mut braces) = (0usize, 0usize);
    for (j, &(c, _)) in toks.iter().enumerate().skip(start) {
        match c {
            '(' | '[' => parens += 1,
            ')' | ']' if parens == 0 => return j.saturating_sub(1).max(start),
            ')' | ']' => parens -= 1,
            '{' => braces += 1,
            '}' if braces == 0 => return j.saturating_sub(1).max(start),
            '}' => {
                braces -= 1;
                if braces == 0 && parens == 0 {
                    return j;
                }
            }
            ';' if parens == 0 && braces == 0 => return j,
            ',' if comma_ends && parens == 0 && braces == 0 => return j,
            _ => {}
        }
    }
    toks.len() - 1
}

/// The module name when `item` is `[pub[(..)]] mod name;`.
fn mod_decl(item: &str) -> Option<String> {
    let rest = strip_vis(item).strip_prefix("mod")?;
    let name = rest.strip_suffix(';')?.trim();
    (rest.starts_with(char::is_whitespace) && !name.is_empty() && name.chars().all(is_ident)).then(|| name.to_string())
}

/// `s` without leading whitespace and a leading `pub`, `pub(crate)` or `pub(in path)`.
fn strip_vis(s: &str) -> &str {
    let s = s.trim_start();
    match s.strip_prefix("pub") {
        Some(r) if r.starts_with('(') => r.split_once(')').map_or(r, |(_, r)| r).trim_start(),
        Some(r) if r.starts_with(char::is_whitespace) => r.trim_start(),
        _ => s,
    }
}

/// `#[test]`, `#[tokio::test]`, `#[rstest]` and `#[test_case(..)]`: the item is a test function.
fn is_test_fn_attr(attr: &str) -> bool {
    let name = attr.split('(').next().unwrap_or(attr);
    matches!(name, "test" | "rstest" | "test_case") || name.ends_with("::test")
}

/// A test function, or `cfg(test)` / `cfg(all(.., test, ..))`: only test builds compile the item.
pub fn is_test_attr(attr: &str) -> bool {
    let cfg = attr.strip_prefix("cfg(").and_then(|r| r.strip_suffix(')'));
    is_test_fn_attr(attr)
        || cfg.is_some_and(|e| e == "test" || e.strip_prefix("all(").and_then(|r| r.strip_suffix(')')).is_some_and(|args| top_level(args).any(|a| a == "test")))
}

/// The comma-separated arguments of `args` that are not nested in parentheses.
pub fn top_level(args: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0i32;
    args.split(move |c| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        c == ',' && depth == 0
    })
    .map(str::trim)
}
