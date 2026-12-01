//! The top-level items of a Rust source file, found by a small lexer: enough to cut a file into
//! items and name each one, without a parser dependency. Anything it cannot read is an error, so
//! a caller refuses rather than guesses.

/// A top-level item: `text[start..end]` runs from its first doc comment, comment or attribute to
/// its closing `}` or `;`, and on to the end of that line when only a comment follows.
#[derive(Debug, PartialEq)]
pub(super) struct Item {
    pub(super) start: usize,
    pub(super) end: usize,
    /// `fn name`, `struct name`, `mod name`, `impl <header>`; for a `use`, a nameless `const _`
    /// or a macro call, the item's whole text with runs of whitespace made one space.
    pub(super) key: String,
    /// A `use`, `extern crate` or `mod name;`: a line that only declares or imports.
    pub(super) decl: bool,
}

/// A file cut into items: `text[..preamble]` holds the inner doc comments and attributes.
#[derive(Debug)]
pub(super) struct Layout {
    pub(super) preamble: usize,
    pub(super) items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok {
    Comment { inner: bool },
    Ident,
    Lit,
    Lifetime,
    Punct(u8),
}

#[derive(Clone, Copy, Debug)]
struct Token {
    tok: Tok,
    start: usize,
    end: usize,
}

fn is_ident_byte(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric() || b >= 0x80
}

/// The line (1-based) of byte `at`, for error messages.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// The end of the quoted string whose opening `"` is at `at`.
fn string_end(text: &str, at: usize) -> Result<usize, String> {
    let b = text.as_bytes();
    let mut i = at + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Err(format!("unclosed string at line {}", line_of(text, at)))
}

/// The end of the char literal or lifetime whose `'` is at `at`, and whether it is a literal.
fn quote_end(text: &str, at: usize) -> Result<(usize, bool), String> {
    let b = text.as_bytes();
    let unclosed = || format!("unclosed char literal at line {}", line_of(text, at));
    if b.get(at + 1) == Some(&b'\\') {
        let escaped = text[at + 2..].chars().next().ok_or_else(unclosed)?;
        let close = text[at + 2 + escaped.len_utf8()..].find('\'').ok_or_else(unclosed)?;
        return Ok((at + 2 + escaped.len_utf8() + close + 1, true));
    }
    let c = text[at + 1..].chars().next().ok_or_else(unclosed)?;
    let after = at + 1 + c.len_utf8();
    if b.get(after) == Some(&b'\'') {
        return Ok((after + 1, true));
    }
    let mut i = at + 1;
    while i < b.len() && is_ident_byte(b[i]) {
        i += 1;
    }
    Ok((i, false))
}

fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let tok = if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        } else if b[i..].starts_with(b"//") {
            i = text[i..].find('\n').map_or(b.len(), |n| i + n);
            Tok::Comment { inner: b[start..].starts_with(b"//!") }
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 0;
            loop {
                if i >= b.len() {
                    return Err(format!("unclosed block comment at line {}", line_of(text, start)));
                }
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            Tok::Comment { inner: b[start..].starts_with(b"/*!") }
        } else if b[i] == b'"' {
            i = string_end(text, i)?;
            Tok::Lit
        } else if b[i] == b'\'' {
            let (end, literal) = quote_end(text, i)?;
            i = end;
            if literal { Tok::Lit } else { Tok::Lifetime }
        } else if b[i].is_ascii_digit() {
            while i < b.len() && (is_ident_byte(b[i]) || (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit))) {
                i += 1;
            }
            Tok::Lit
        } else if is_ident_byte(b[i]) {
            while i < b.len() && is_ident_byte(b[i]) {
                i += 1;
            }
            let hashes = b[i..].iter().take_while(|&&c| c == b'#').count();
            match (&text[start..i], b.get(i + hashes)) {
                // A raw string: its end is a `"` followed by as many `#`.
                ("r" | "br" | "cr", Some(b'"')) => {
                    let close = format!("\"{}", "#".repeat(hashes));
                    let body = i + hashes + 1;
                    let n = text[body..].find(&close).ok_or_else(|| format!("unclosed raw string at line {}", line_of(text, start)))?;
                    i = body + n + close.len();
                    Tok::Lit
                }
                ("b" | "c", Some(b'"')) => {
                    i = string_end(text, i)?;
                    Tok::Lit
                }
                ("b", Some(b'\'')) => {
                    i = quote_end(text, i)?.0;
                    Tok::Lit
                }
                // A raw identifier, `r#match`.
                ("r", Some(&c)) if hashes == 1 && is_ident_byte(c) => {
                    i += 1;
                    while i < b.len() && is_ident_byte(b[i]) {
                        i += 1;
                    }
                    Tok::Ident
                }
                _ => Tok::Ident,
            }
        } else {
            i += 1;
            Tok::Punct(b[start])
        };
        out.push(Token { tok, start, end: i });
    }
    Ok(out)
}

/// The index just past the bracket group that opens at `toks[at]`.
fn group_end(text: &str, toks: &[Token], at: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate().skip(at) {
        match t.tok {
            Tok::Punct(b'{' | b'(' | b'[') => depth += 1,
            Tok::Punct(b'}' | b')' | b']') => {
                depth = depth.checked_sub(1).ok_or_else(|| format!("unbalanced `{}` at line {}", &text[t.start..t.end], line_of(text, t.start)))?;
                if depth == 0 {
                    return Ok(i + 1);
                }
            }
            _ => {}
        }
    }
    Err(format!("unclosed bracket at line {}", line_of(text, toks[at].start)))
}

/// The identifier `toks[i]`, if it is one.
fn ident_at<'a>(text: &'a str, toks: &[Token], i: usize) -> Option<&'a str> {
    toks.get(i).filter(|t| t.tok == Tok::Ident).map(|t| &text[t.start..t.end])
}

/// The index past the qualifiers that start at `toks[i]`: `async`, `unsafe`, `extern "C"`, a
/// `const` before `fn` and the like.
fn after_qualifiers(text: &str, toks: &[Token], mut i: usize) -> usize {
    let word = |i: usize| ident_at(text, toks, i);
    loop {
        match word(i) {
            Some("default" | "async" | "unsafe" | "safe") => i += 1,
            Some("extern") if word(i + 1) != Some("crate") => i += if toks.get(i + 1).is_some_and(|t| t.tok == Tok::Lit) { 2 } else { 1 },
            Some("const") if matches!(word(i + 1), Some("fn" | "unsafe" | "async" | "extern")) => i += 1,
            _ => return i,
        }
    }
}

/// `s` with each run of whitespace made one space.
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cuts `text` into its preamble and top-level items.
pub(super) fn layout(text: &str) -> Result<Layout, String> {
    let toks = tokens(text)?;
    let punct = |i: usize, c: u8| toks.get(i).is_some_and(|t| t.tok == Tok::Punct(c));
    let word = |i: usize| ident_at(text, &toks, i);

    // Inner doc comments and attributes, with any plain comments between them.
    let (mut preamble, mut first, mut t) = (0, 0, 0);
    while let Some(tok) = toks.get(t) {
        match tok.tok {
            Tok::Comment { inner: true } => t += 1,
            Tok::Comment { inner: false } => {
                t += 1;
                continue;
            }
            Tok::Punct(b'#') if punct(t + 1, b'!') && punct(t + 2, b'[') => t = group_end(text, &toks, t + 2)?,
            _ => break,
        }
        preamble = toks[t - 1].end;
        first = t;
    }

    let mut items = Vec::new();
    let mut t = first;
    while t < toks.len() {
        let start = toks[t].start;
        while t < toks.len() {
            match toks[t].tok {
                Tok::Comment { .. } => t += 1,
                Tok::Punct(b'#') if punct(t + 1, b'[') => t = group_end(text, &toks, t + 1)?,
                _ => break,
            }
        }
        let Some(head_tok) = toks.get(t) else { break };
        let head = head_tok.start;
        let mut i = t;
        if word(i) == Some("pub") {
            i = if punct(i + 1, b'(') { group_end(text, &toks, i + 1)? } else { i + 1 };
        }
        let i = after_qualifiers(text, &toks, i);
        let keyword = word(i);
        // (key, ends at its first `;`, decl); a key of `None` is the item's own text.
        let (key, semi, decl): (Option<String>, bool, bool) = match keyword {
            Some("use") => (None, true, true),
            Some("extern") => (word(i + 2).map(|name| format!("extern crate {name}")), true, true),
            Some(kw @ ("const" | "static" | "type")) => {
                let name = if word(i + 1) == Some("mut") { word(i + 2) } else { word(i + 1) };
                (name.filter(|n| *n != "_").map(|n| format!("{kw} {n}")), true, false)
            }
            Some("mod") => {
                let declared = punct(i + 2, b';');
                (word(i + 1).map(|n| format!("mod {n}")), declared, declared)
            }
            Some(kw @ ("fn" | "struct" | "enum" | "union" | "trait")) => (word(i + 1).map(|n| format!("{kw} {n}")), false, false),
            Some("macro_rules") if punct(i + 1, b'!') => (word(i + 2).map(|n| format!("macro_rules! {n}")), false, false),
            Some("impl") => {
                let open = toks[i..].iter().position(|t| t.tok == Tok::Punct(b'{')).map(|n| i + n);
                (open.map(|open| squash(&text[head..toks[open].start])), false, false)
            }
            _ => (None, false, false),
        };
        // The item ends at its first `;` outside brackets, or, unless it is one that ends with a
        // `;` (a `const` may hold a struct literal), at the `}` that closes its body.
        let mut depth = 0usize;
        let mut end = None;
        for (n, tok) in toks.iter().enumerate().skip(i) {
            match tok.tok {
                Tok::Punct(b'{' | b'(' | b'[') => depth += 1,
                Tok::Punct(c @ (b'}' | b')' | b']')) => {
                    depth = depth.checked_sub(1).ok_or_else(|| format!("unbalanced `{}` at line {}", c as char, line_of(text, tok.start)))?;
                    if depth == 0 && c == b'}' && !semi {
                        end = Some(n);
                        break;
                    }
                }
                Tok::Punct(b';') if depth == 0 => {
                    end = Some(n);
                    break;
                }
                _ => {}
            }
        }
        let last = end.ok_or_else(|| format!("the item at line {} has no end", line_of(text, head)))?;
        t = last + 1;
        let mut end = toks[last].end;
        let key = key.unwrap_or_else(|| squash(&text[head..end]));
        // A comment after the item on its own line belongs to it.
        if let Some(next) = toks.get(t)
            && matches!(next.tok, Tok::Comment { .. })
            && !text[end..next.start].contains('\n')
        {
            end = next.end;
            t += 1;
        }
        items.push(Item { start, end, key, decl });
    }
    Ok(Layout { preamble, items })
}

/// The tokens of `text` other than its visibilities (`pub`, `pub(...)`), and the span of the
/// visibility in front of each, if it has one.
fn unvis(text: &str) -> Result<(Vec<Token>, Vec<Option<(usize, usize)>>), String> {
    let toks = tokens(text)?;
    let (mut kept, mut vis, mut pending, mut i) = (Vec::new(), Vec::new(), None, 0);
    while let Some(tok) = toks.get(i) {
        if ident_at(text, &toks, i) == Some("pub") {
            let end = if toks.get(i + 1).is_some_and(|t| t.tok == Tok::Punct(b'(')) { group_end(text, &toks, i + 1)? } else { i + 1 };
            pending = Some((tok.start, toks[end - 1].end));
            i = end;
        } else {
            kept.push(*tok);
            vis.push(pending.take());
            i += 1;
        }
    }
    Ok((kept, vis))
}

fn spelled<'a>(text: &'a str, toks: &[Token]) -> Vec<&'a str> {
    toks.iter().map(|t| &text[t.start..t.end]).collect()
}

/// `text` as its tokens one space apart, without any `pub` or `pub(...)`: what two versions of an
/// item that differ only in layout and visibility have in common.
pub(super) fn shape(text: &str) -> Result<String, String> {
    Ok(spelled(text, &unvis(text)?.0).join(" "))
}

/// The member a visibility in front of `toks[k]` belongs to: `fn name`, `struct Name`, `const
/// NAME` and the like, or `name:` for a named field.
fn member(text: &str, toks: &[Token], k: usize) -> Option<String> {
    let starts = k == 0 || matches!(toks[k - 1].tok, Tok::Comment { .. } | Tok::Punct(b'{' | b'}' | b'(' | b';' | b',' | b']'));
    let word = |i: usize| ident_at(text, toks, i);
    let colon = |i: usize| toks.get(i).is_some_and(|t| t.tok == Tok::Punct(b':'));
    if !starts {
        return None;
    }
    let i = after_qualifiers(text, toks, k);
    match word(i)? {
        kw @ ("fn" | "struct" | "enum" | "union" | "trait" | "type" | "mod" | "const" | "static") => {
            let name = word(i + 1).filter(|&n| n != "mut").or_else(|| word(i + 2))?;
            Some(format!("{kw} {name}"))
        }
        name if i == k && colon(k + 1) && !colon(k + 2) => Some(format!("{name}:")),
        _ => None,
    }
}

fn span_of(text: &str, span: Option<(usize, usize)>) -> Option<&str> {
    span.map(|(a, b)| &text[a..b])
}

/// `ours` with the visibility changes the upstream made from `before` to `after`, two versions of
/// one item. Each change goes on the member it is in front of, which `before` and `ours` must
/// each name once, with the same visibility.
pub(super) fn carry_vis(before: &str, after: &str, ours: &str) -> Result<String, String> {
    let ((was_toks, was), (now_toks, now), (our_toks, our)) = (unvis(before)?, unvis(after)?, unvis(ours)?);
    if spelled(before, &was_toks) != spelled(after, &now_toks) {
        return Err("it changes beyond its visibility".to_string());
    }
    let mut edits = Vec::new();
    for k in 0..was.len() {
        let (from, to) = (span_of(before, was[k]), span_of(after, now[k]));
        if from == to {
            continue;
        }
        let at = &before[was_toks[k].start..was_toks[k].end];
        let key = member(before, &was_toks, k).ok_or_else(|| format!("the visibility before `{at}` changes, and it names no field or item"))?;
        let named = |text: &str, toks: &[Token]| (0..toks.len()).filter(|&j| member(text, toks, j).as_ref() == Some(&key)).collect::<Vec<_>>();
        if named(before, &was_toks) != [k] {
            return Err(format!("the upstream names `{key}` more than once"));
        }
        let [j] = named(ours, &our_toks)[..] else { return Err(format!("we do not name `{key}` once")) };
        if span_of(ours, our[j]) != from {
            return Err(format!("our `{key}` has a visibility of its own"));
        }
        edits.push(match (our[j], to) {
            (Some((a, b)), Some(to)) => (a, b, to.to_string()),
            // The blanks after a visibility go with it.
            (Some((a, b)), None) => (a, ours.len() - ours[b..].trim_start_matches([' ', '\t']).len(), String::new()),
            (None, Some(to)) => (our_toks[j].start, our_toks[j].start, format!("{to} ")),
            (None, None) => continue,
        });
    }
    edits.sort_by_key(|e| e.0);
    let mut out = ours.to_string();
    for (a, b, text) in edits.into_iter().rev() {
        out.replace_range(a..b, &text);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<String> {
        layout(text).unwrap().items.into_iter().map(|i| i.key).collect()
    }

    #[test]
    fn items_are_named_and_cut_whole() {
        let text = r##"//! Module docs.
#![allow(dead_code)]

// A plain comment.
use std::fmt; // formatting
use super::{a, b};

/// Docs with a brace { in them.
#[derive(Debug)]
pub(crate) struct Point { x: f32, y: f32 }

pub struct Unit;
struct Tuple(u8, [u8; 3]);

const LIMIT: Point = Point { x: 1.0, y: 2.0 };
const _: () = assert!(true);
static mut COUNT: usize = 0;
pub const fn twice(x: u32) -> u32 { x * 2 }
pub(super) async unsafe fn odd<'a>(s: &'a str) -> char { let _ = "}"; let _ = r#"{"#; '{' }

impl<'a> fmt::Display for Point { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{{") } }
impl Point {
    fn len(&self) -> f32 { self.x }
} // trailing note

macro_rules! twice { ($e:expr) => { $e * 2 }; }
cmd!(Undo, "undo");
mod inline { fn f() {} }
#[cfg(test)]
mod tests;
extern crate alloc;
"##;
        let layout = layout(text).unwrap();
        assert_eq!(&text[..layout.preamble], "//! Module docs.\n#![allow(dead_code)]");
        let keys: Vec<&str> = layout.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "use std::fmt;",
                "use super::{a, b};",
                "struct Point",
                "struct Unit",
                "struct Tuple",
                "const LIMIT",
                "const _: () = assert!(true);",
                "static COUNT",
                "fn twice",
                "fn odd",
                "impl<'a> fmt::Display for Point",
                "impl Point",
                "macro_rules! twice",
                "cmd!(Undo, \"undo\");",
                "mod inline",
                "mod tests",
                "extern crate alloc",
            ]
        );
        let decls: Vec<&str> = layout.items.iter().filter(|i| i.decl).map(|i| i.key.as_str()).collect();
        assert_eq!(decls, ["use std::fmt;", "use super::{a, b};", "mod tests", "extern crate alloc"]);
        let item = |key: &str| layout.items.iter().find(|i| i.key == key).unwrap();
        let point = item("struct Point");
        assert!(text[point.start..point.end].starts_with("/// Docs with a brace { in them.\n#[derive(Debug)]\npub(crate) struct"));
        assert_eq!(&text[item("use std::fmt;").start..item("use std::fmt;").end], "// A plain comment.\nuse std::fmt; // formatting");
        assert!(text[item("impl Point").start..item("impl Point").end].ends_with("} // trailing note"));
        assert!(text[item("mod tests").start..].starts_with("#[cfg(test)]\nmod tests;"));
    }

    #[test]
    fn shape_ignores_layout_and_visibility() {
        let shape = |text| shape(text).unwrap();
        assert_eq!(shape("pub(super) fn f(x: u32)\n{\n    x\n}"), shape("fn f(x: u32) { x }"));
        assert_eq!(shape("impl A {\n    pub fn g(&self) {}\n}"), shape("impl A { fn g(&self) {} }"));
        assert_ne!(shape("fn f() { 1 }"), shape("fn f() { 2 }"));
        assert_ne!(shape("fn f() { \"a  b\" }"), shape("fn f() { \"a b\" }"));
    }

    #[test]
    fn visibility_changes_land_on_the_member_they_belong_to() {
        let before = "/// S.\nstruct S {\n    a: u32,\n    pub b: u8,\n}";
        let after = "/// S.\npub(super) struct S {\n    pub(super) a: u32,\n    b: u8,\n}";
        let ours = "/// S.\nstruct S {\n    b: u8,\n    a: u32,\n    ours: bool,\n}";
        let carried = "/// S.\npub(super) struct S {\n    b: u8,\n    pub(super) a: u32,\n    ours: bool,\n}";
        assert_eq!(carry_vis(before, after, "/// S.\nstruct S {\n    pub b: u8,\n    a: u32,\n    ours: bool,\n}"), Ok(carried.to_string()));
        assert_eq!(carry_vis(before, after, ours).unwrap_err(), "our `b:` has a visibility of its own");
        let (before, after) = ("impl A {\n    async fn run() {}\n}", "impl A {\n    pub(crate) async fn run() {}\n}");
        assert_eq!(carry_vis(before, after, "impl A {\n    async fn run() { 1 }\n}").unwrap(), "impl A {\n    pub(crate) async fn run() { 1 }\n}");
        assert_eq!(carry_vis(before, after, "impl A {\n    fn other() {}\n}").unwrap_err(), "we do not name `fn run` once");
        assert_eq!(carry_vis(before, before, "anything at all").unwrap(), "anything at all");
        assert_eq!(
            carry_vis("struct T(u8);", "struct T(pub u8);", "struct T(u8);").unwrap_err(),
            "the visibility before `u8` changes, and it names no field or item"
        );
        assert_eq!(carry_vis("fn f() { 1 }", "fn f() { 2 }", "fn f() { 1 }").unwrap_err(), "it changes beyond its visibility");
    }

    #[test]
    fn unreadable_text_is_an_error() {
        assert!(layout("fn f() { \"open }").unwrap_err().contains("unclosed string"));
        assert!(layout("fn f() {").unwrap_err().contains("no end"));
        assert!(layout("fn f() }").unwrap_err().contains("unbalanced"));
        assert!(layout("/* /* */").unwrap_err().contains("unclosed block comment"));
        assert_eq!(keys("fn f() { let c = '\\''; let l: &'static str = \"\"; }\nfn g() {}"), ["fn f", "fn g"]);
        assert_eq!(keys("fn r#match() {}\nconst B: &[u8] = b\"}\";"), ["fn r#match", "const B"]);
    }
}
