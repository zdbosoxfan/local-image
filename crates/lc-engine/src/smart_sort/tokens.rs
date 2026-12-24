//! Smart Sort export path name tokens. Pure engine logic: patterns are expanded from
//! [`TokenValues`] and sanitized per path segment; callers build the final export plan.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TokenValues {
    pub event: String,
    pub folder: String,
    pub person: Option<String>,
    pub session: Option<String>,
    pub captured: Option<String>,
    pub camera: Option<String>,
    pub original: Option<String>,
    pub seq: Option<u32>,
}

pub const DEFAULT_FOLDER_PATTERN: &str = "{event}/{folder}";

pub fn validate(pattern: &str, allow_file_tokens: bool) -> Result<(), String> {
    parse_pattern(pattern, allow_file_tokens)?;
    Ok(())
}

pub fn expand_folder(pattern: &str, v: &TokenValues) -> Result<PathBuf, String> {
    validate(pattern, false)?;
    let mut path = PathBuf::new();
    for segment in pattern.split('/') {
        let expanded = render(&parse(segment, false)?, v)?;
        let cleaned = sanitize_component(&expanded);
        if !cleaned.is_empty() {
            path.push(cleaned);
        }
    }
    Ok(path)
}

pub fn expand_file(pattern: &str, v: &TokenValues) -> Result<String, String> {
    let expanded = render(&parse_pattern(pattern, true)?, v)?;
    Ok(sanitize_component(&expanded))
}

pub fn dedupe_paths(paths: Vec<(String, PathBuf)>) -> Vec<(String, PathBuf)> {
    let mut used = std::collections::BTreeSet::new();
    let mut suffixes = std::collections::BTreeMap::<String, usize>::new();
    paths
        .into_iter()
        .map(|(key, path)| {
            let folded = crate::export::fold_key(&path.to_string_lossy());
            if used.insert(folded.clone()) {
                return (key, path);
            }
            let n = suffixes.entry(folded).or_insert(2);
            loop {
                let candidate = add_suffix(&path, *n);
                *n += 1;
                if used.insert(crate::export::fold_key(&candidate.to_string_lossy())) {
                    return (key, candidate);
                }
            }
        })
        .collect()
}

enum Piece<'a, T> {
    Text(&'a str),
    Token(T),
}

#[derive(Clone, Copy)]
enum Token {
    Event,
    Folder,
    Person,
    Session,
    Date,
    Camera,
    Original,
    /// Zero padding width, if any.
    Seq(Option<usize>),
}

fn parse_pattern(pattern: &str, allow_file_tokens: bool) -> Result<Vec<Piece<'_, Token>>, String> {
    if allow_file_tokens && (pattern.contains('/') || pattern.contains('\\')) {
        return Err("file pattern cannot contain '/'".into());
    }
    if pattern.starts_with('/') || pattern.starts_with('\\') {
        return Err("folder pattern must be relative".into());
    }
    parse(pattern, allow_file_tokens)
}

/// Splits a pattern into text and classified tokens. Brace errors anywhere in the pattern
/// are reported before token errors, and tokens are classified left to right.
fn parse(pattern: &str, allow_file_tokens: bool) -> Result<Vec<Piece<'_, Token>>, String> {
    scan(pattern)?
        .into_iter()
        .map(|piece| match piece {
            Piece::Text(text) => Ok(Piece::Text(text)),
            Piece::Token(name) => classify(name, allow_file_tokens).map(Piece::Token),
        })
        .collect()
}

fn scan(pattern: &str) -> Result<Vec<Piece<'_, &str>>, String> {
    let mut pieces = Vec::new();
    let mut rest = pattern;
    while let Some(at) = rest.find(['{', '}']) {
        if rest[at..].starts_with('}') {
            return Err("unmatched '}'".into());
        }
        if at > 0 {
            pieces.push(Piece::Text(&rest[..at]));
        }
        let after = &rest[at + 1..];
        let end = after.find('}').ok_or("unclosed token placeholder")?;
        if end == 0 {
            return Err("empty token placeholder".into());
        }
        pieces.push(Piece::Token(&after[..end]));
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        pieces.push(Piece::Text(rest));
    }
    Ok(pieces)
}

fn classify(name: &str, allow_file_tokens: bool) -> Result<Token, String> {
    let file_only = name == "seq" || name.starts_with("seq:") || name == "original";
    if file_only && !allow_file_tokens {
        return Err(format!("token not allowed in folder pattern: {{{name}}}"));
    }
    if let Some(width) = name.strip_prefix("seq:") {
        let width: usize = width.parse().map_err(|_| format!("invalid sequence padding {{{name}}}"))?;
        if !(1..=9).contains(&width) {
            return Err(format!("sequence padding must be 1..=9 in {{{name}}}"));
        }
        return Ok(Token::Seq(Some(width)));
    }
    match name {
        "event" => Ok(Token::Event),
        "folder" => Ok(Token::Folder),
        "person" => Ok(Token::Person),
        "session" => Ok(Token::Session),
        "date" => Ok(Token::Date),
        "camera" => Ok(Token::Camera),
        "original" => Ok(Token::Original),
        "seq" => Ok(Token::Seq(None)),
        _ => Err(format!("unknown token {{{name}}}")),
    }
}

fn render(pieces: &[Piece<'_, Token>], v: &TokenValues) -> Result<String, String> {
    let mut out = String::new();
    for piece in pieces {
        match *piece {
            Piece::Text(text) => out.push_str(text),
            Piece::Token(token) => out.push_str(&token_value(token, v)?),
        }
    }
    Ok(out)
}

fn token_value(token: Token, v: &TokenValues) -> Result<String, String> {
    match token {
        Token::Event => Ok(v.event.clone()),
        Token::Folder => Ok(v.folder.clone()),
        Token::Person => Ok(v.person.clone().unwrap_or_default()),
        Token::Session => Ok(v.session.clone().unwrap_or_default()),
        Token::Date => Ok(capture_date(v.captured.as_deref())),
        Token::Camera => Ok(v.camera.as_deref().filter(|s| !s.is_empty()).unwrap_or("Unknown camera").to_string()),
        Token::Original => Ok(v.original.clone().unwrap_or_default()),
        Token::Seq(width) => seq_value(v.seq, width),
    }
}

fn capture_date(captured: Option<&str>) -> String {
    match captured {
        Some(s)
            if s.as_bytes()
                .get(..10)
                .is_some_and(|d| d.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() })) =>
        {
            s.get(..10).unwrap_or("No date").to_string()
        }
        _ => "No date".into(),
    }
}

fn seq_value(seq: Option<u32>, width: Option<usize>) -> Result<String, String> {
    match seq {
        Some(n) => match width {
            Some(w) => Ok(format!("{:0width$}", n, width = w)),
            None => Ok(n.to_string()),
        },
        None => Err("sequence token requires a sequence number".into()),
    }
}

fn sanitize_component(s: &str) -> String {
    let cleaned: String = s.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string()
}

fn add_suffix(path: &Path, suffix: usize) -> PathBuf {
    let mut p = path.to_path_buf();
    let suffix = format!(" ({suffix})");
    if let Some(name) = p.file_name() {
        let mut new_name = name.to_os_string();
        new_name.push(suffix.as_str());
        p.set_file_name(new_name);
    } else {
        p.push(suffix);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn each_token_expands() {
        let v = TokenValues {
            event: "Event".into(),
            folder: "Folder".into(),
            person: Some("Person".into()),
            session: Some("Session".into()),
            captured: Some("2026-10-05T12:34:56".into()),
            camera: Some("Sony A7".into()),
            original: Some("IMG_0001".into()),
            seq: Some(7),
        };
        assert_eq!(
            norm(&expand_folder("{event}/{folder}/{person}/{session}/{date}/{camera}", &v).unwrap()),
            "Event/Folder/Person/Session/2026-10-05/Sony A7"
        );
        assert_eq!(
            expand_file("{event}_{folder}_{person}_{session}_{date}_{camera}_{seq}_{original}", &v).unwrap(),
            "Event_Folder_Person_Session_2026-10-05_Sony A7_7_IMG_0001"
        );
    }

    #[test]
    fn date_and_camera_defaults() {
        let v = TokenValues { event: "E".into(), folder: "F".into(), ..Default::default() };
        assert_eq!(norm(&expand_folder("{date}/{camera}", &v).unwrap()), "No date/Unknown camera");
        let malformed = TokenValues { captured: Some("2026-10-0é".into()), ..v };
        assert_eq!(norm(&expand_folder("{date}", &malformed).unwrap()), "No date");
    }

    #[test]
    fn empty_values_drop_folder_segments() {
        let v = TokenValues { event: "E".into(), folder: "F".into(), ..Default::default() };
        assert_eq!(norm(&expand_folder("{event}/{person}/{session}/{folder}", &v).unwrap()), "E/F");
    }

    #[test]
    fn sequence_padding() {
        let v = TokenValues { event: "E".into(), folder: "F".into(), seq: Some(7), ..Default::default() };
        assert_eq!(expand_file("{seq}", &v).unwrap(), "7");
        assert_eq!(expand_file("{seq:1}", &v).unwrap(), "7");
        assert_eq!(expand_file("{seq:4}", &v).unwrap(), "0007");
        assert!(validate("{seq:0}", true).is_err());
        assert!(validate("{seq:10}", true).is_err());
    }

    #[test]
    fn unsafe_chars_are_sanitized_per_segment() {
        let v = TokenValues { event: "Event: side?".into(), folder: "F\\lder*".into(), ..Default::default() };
        let path = expand_folder("{event}/{folder}", &v).unwrap();
        assert_eq!(norm(&path), "Event_ side_/F_lder_");
    }

    #[test]
    fn unknown_token_is_an_error() {
        let err = validate("{event}/{wat}", false).unwrap_err();
        assert!(err.contains("unknown token {wat}"));
        let err = validate("{event}_{wat}", true).unwrap_err();
        assert!(err.contains("unknown token {wat}"));
    }

    #[test]
    fn dotdot_cannot_escape() {
        let v = TokenValues { event: "..".into(), folder: "F".into(), ..Default::default() };
        assert_eq!(norm(&expand_folder("{event}/{folder}", &v).unwrap()), "F");
        assert_eq!(norm(&expand_folder("..", &v).unwrap()), "");
    }

    #[test]
    fn file_pattern_rejects_slash() {
        assert!(validate("{event}/{folder}", true).is_err());
    }

    #[test]
    fn dedupe_adds_suffix_case_insensitively() {
        let paths = vec![
            ("one".to_string(), PathBuf::from("one/two")),
            ("two".to_string(), PathBuf::from("one/two")),
            ("three".to_string(), PathBuf::from("ONE/two")),
            ("four".to_string(), PathBuf::from("one/three")),
        ];
        let out = dedupe_paths(paths);
        assert_eq!(out[0].0, "one");
        assert_eq!(norm(&out[0].1), "one/two");
        assert_eq!(out[1].0, "two");
        assert_eq!(norm(&out[1].1), "one/two (2)");
        assert_eq!(out[2].0, "three");
        assert_eq!(norm(&out[2].1), "ONE/two (3)");
        assert_eq!(out[3].0, "four");
        assert_eq!(norm(&out[3].1), "one/three");
    }

    #[test]
    fn error_messages_and_precedence() {
        let err = |pattern: &str, file: bool| validate(pattern, file).unwrap_err();
        assert_eq!(err("{seq}", false), "token not allowed in folder pattern: {seq}");
        assert_eq!(err("{seq:x}", false), "token not allowed in folder pattern: {seq:x}");
        assert_eq!(err("{original}", false), "token not allowed in folder pattern: {original}");
        assert_eq!(err("{seq:x}", true), "invalid sequence padding {seq:x}");
        assert_eq!(err("{seq:12}", true), "sequence padding must be 1..=9 in {seq:12}");
        assert_eq!(err("{a{b}", true), "unknown token {a{b}");
        // Brace errors anywhere in the pattern win over token errors.
        assert_eq!(err("{wat}/{event", false), "unclosed token placeholder");
        assert_eq!(err("{wat}_x}", true), "unmatched '}'");
        assert_eq!(err("{wat}_{}", true), "empty token placeholder");
        // Tokens are checked left to right.
        assert_eq!(err("{wat}_{seq:0}", true), "unknown token {wat}");
        assert_eq!(err("{seq:0}_{wat}", true), "sequence padding must be 1..=9 in {seq:0}");
        // The whole pattern is checked before any value is needed.
        assert_eq!(expand_file("{seq}_{wat}", &TokenValues::default()).unwrap_err(), "unknown token {wat}");
        assert_eq!(expand_folder("{event}/{wat", &TokenValues::default()).unwrap_err(), "unclosed token placeholder");
    }

    #[test]
    fn literals_and_values_keep_their_segments() {
        let v = TokenValues { event: "a/b".into(), folder: "F".into(), seq: Some(3), ..Default::default() };
        assert_eq!(norm(&expand_folder("x {event} é/{folder}-y//z", &v).unwrap()), "x a_b é/F-y/z");
        assert_eq!(expand_file("é{seq:2}-{event}.", &v).unwrap(), "é03-a_b");
        assert_eq!(expand_file("plain", &v).unwrap(), "plain");
        assert_eq!(norm(&expand_folder("", &v).unwrap()), "");
    }
}

#[cfg(test)]
mod ds_tests {
    use super::*;
    #[test]
    fn ds_finding_duplicate_folders_and_bad_date() {
        assert_eq!(capture_date(Some("abcd-ef-ghij")), "No date");
        assert_eq!(capture_date(Some("2026-10-09T12:00:00")), "2026-10-09");
        let paths = dedupe_paths((0..10_000).map(|i| (i.to_string(), PathBuf::from("same"))).collect());
        assert_eq!(paths.last().unwrap().1, PathBuf::from("same (10000)"));
        let paths = dedupe_paths(vec![("1".into(), "same (2)".into()), ("2".into(), "same".into()), ("3".into(), "SAME".into())]);
        assert_eq!(paths[2].1, PathBuf::from("SAME (3)"));
    }

    #[test]
    fn folders_that_differ_only_in_unicode_form_stay_two() {
        let paths = dedupe_paths(vec![("1".into(), "Caf\u{e9}".into()), ("2".into(), "Cafe\u{301}".into())]);
        assert_eq!(paths[1].1, PathBuf::from("Cafe\u{301} (2)"));
    }
}
