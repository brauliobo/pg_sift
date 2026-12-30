//! The definition of an index: lines of `key=value`, given to `sift_create` and kept in the manifest.
//!
//! Queue and table are read through a connection that no privilege limits, so the definition is not trusted: every SQL key is
//! accepted only in the exact form `sift_attach` writes, and the text expression only as columns of the table (alias `t`),
//! literals and pure functions. A sub-select, a separator, a comment, a variable or a function with side effects cannot be spelled.
use sift_host::SiftError;

const MAX_NAME: usize = 63;
const MAX_IDENTIFIER: usize = 192;
const MAX_EXPRESSION: usize = 4096;
const MAX_FORM: usize = 1023;

const FUNCTIONS: &[&str] = &[
    "concat",
    "concat_ws",
    "ifnull",
    "coalesce",
    "nullif",
    "if",
    "lower",
    "upper",
    "lcase",
    "ucase",
    "trim",
    "ltrim",
    "rtrim",
    "substring",
    "substr",
    "mid",
    "left",
    "right",
    "replace",
    "regexp_replace",
    "char",
    "length",
    "char_length",
    "cast",
    "convert",
    "json_value",
    "json_unquote",
    "json_extract",
    "lpad",
    "rpad",
    "repeat",
    "reverse",
    "hex",
    "unhex",
    "date_format",
    "format",
];

const KEYWORDS: &[&str] = &[
    "null", "is", "not", "and", "or", "as", "using", "case", "when", "then", "else", "end", "char", "signed",
    "unsigned", "integer", "decimal", "date", "datetime", "time", "binary", "utf8mb4", "utf8mb3", "utf8", "latin1",
    "ascii",
];

/// The SQL that reaches the rows of an index. Only `Definition::parse` makes one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rows {
    pub queue: String,
    pub key: String,
    pub source: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Definition {
    text: String,
    rows: Option<Rows>,
}

pub fn is_index_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Definition {
    pub fn parse(name: &str, text: String) -> Result<Self, SiftError> {
        let rows = rows_of(name, &text).map_err(SiftError::invalid)?;
        Ok(Self { text, rows })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// `None` for an index that is fed by hand.
    pub const fn rows(&self) -> Option<&Rows> {
        self.rows.as_ref()
    }

    pub fn value(&self, key: &str) -> Option<&str> {
        value(&self.text, key)
    }

    pub fn number(&self, key: &str, default: f64) -> f64 {
        self.value(key).map_or(default, leading_number)
    }

    pub fn flag(&self, key: &str, default: bool) -> bool {
        self.number(key, f64::from(u8::from(default))) != 0.0
    }
}

fn value<'t>(text: &'t str, key: &str) -> Option<&'t str> {
    text.split('\n').find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
}

/// The number a text begins with, 0 when it begins with none.
fn leading_number(text: &str) -> f64 {
    let text = text.trim_start();
    let end = text.bytes().take_while(|b| b.is_ascii_digit() || b"+-.eE".contains(b)).count();
    (1..=end).rev().find_map(|len| text[..len].parse().ok()).unwrap_or(0.0)
}

fn rows_of(name: &str, text: &str) -> Result<Option<Rows>, &'static str> {
    if !is_index_name(name) {
        return Err("sift: an index name is 1 to 63 letters, digits or underscores");
    }
    let found = ["queue", "keyexpr", "source", "textexpr", "database", "table"].map(|key| value(text, key));
    if found.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [Some(queue), Some(key), Some(source), Some(expression), Some(database), Some(table)] = found else {
        return Err(
            "sift: the definition of an index has queue, keyexpr, source, textexpr, database and table, or none of them",
        );
    };
    if !is_identifier(database) || !is_identifier(table) {
        return Err("sift: the database and the table of an index are names without backticks");
    }
    if queue != format!("`{database}`.`sift_q_{name}`") {
        return Err("sift: the queue of an index is sift_q_<index> in its database");
    }
    if !is_key_and_source(name, database, table, key, source) {
        return Err("sift: the key and the source of an index are in the forms sift_attach writes");
    }
    if !is_expression(expression) {
        return Err(
            "sift: the text expression of an index combines the columns of the table (t.col), literals and string functions",
        );
    }
    Ok(Some(Rows { queue: queue.into(), key: key.into(), source: source.into(), text: expression.into() }))
}

/// A name as the server stores it: no backtick, which could close the quotes, and no control character.
fn is_identifier(name: &str) -> bool {
    (1..=MAX_IDENTIFIER).contains(&name.len()) && !name.bytes().any(|b| b == b'`' || b < 0x20 || b == 0x7f)
}

/// The name in backticks that `text` begins with, and what follows it.
fn quoted(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix('`')?.split_once('`').filter(|(name, _)| is_identifier(name))
}

fn is_key_and_source(name: &str, database: &str, table: &str, key: &str, source: &str) -> bool {
    if key == "k.kid" {
        let start = format!("`{database}`.`sift_k_{name}` k JOIN `{database}`.`{table}` t ON ");
        return start.len() <= MAX_FORM && source.strip_prefix(&start).is_some_and(is_join);
    }
    let whole_column = key.strip_prefix("t.").and_then(quoted).is_some_and(|(_, rest)| rest.is_empty());
    whole_column && source == format!("`{database}`.`{table}` t")
}

/// ``t.`a` = k.`a` AND t.`b` = k.`b` ``: a key table joined with the table on its key columns.
fn is_join(text: &str) -> bool {
    text.split(" AND t.").enumerate().all(|(i, part)| {
        let column = if i == 0 { part.strip_prefix("t.") } else { Some(part) };
        column.and_then(quoted).is_some_and(|(name, rest)| rest == format!(" = k.`{name}`"))
    })
}

fn is_expression(text: &str) -> bool {
    let mut rest = skip_blanks(text);
    if rest.is_empty() || text.len() > MAX_EXPRESSION {
        return false;
    }
    let mut depth = 0_u32;
    while !rest.is_empty() {
        let after = match rest.as_bytes()[0] {
            b'(' => {
                depth += 1;
                rest.get(1..)
            }
            b')' => {
                let Some(outer) = depth.checked_sub(1) else {
                    return false;
                };
                depth = outer;
                rest.get(1..)
            }
            _ => after_token(rest),
        };
        let Some(after) = after else {
            return false;
        };
        rest = skip_blanks(after);
    }
    depth == 0
}

fn skip_blanks(text: &str) -> &str {
    text.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b')
}

/// What follows the first token, `None` when an expression may not contain it.
fn after_token(text: &str) -> Option<&str> {
    let first = text.chars().next()?;
    match first {
        '\'' => after_literal(&text[1..]),
        't' if text[1..].starts_with('.') => after_column(&text[2..]),
        '0'..='9' => Some(text.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')),
        'a'..='z' | 'A'..='Z' => after_word(text),
        _ if text.starts_with("--") || text.starts_with("/*") => None,
        '!' => text.strip_prefix("!="),
        ',' | '+' | '-' | '*' | '/' | '=' | '<' | '>' => Some(&text[1..]),
        _ => None,
    }
}

/// `text` begins after the opening quote. A backslash is refused: its meaning depends on `sql_mode`.
fn after_literal(mut text: &str) -> Option<&str> {
    loop {
        let (inside, rest) = text.split_once('\'')?;
        if inside.contains('\\') {
            return None;
        }
        match rest.strip_prefix('\'') {
            Some(more) => text = more,
            None => return Some(rest),
        }
    }
}

const fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn after_column(text: &str) -> Option<&str> {
    if text.starts_with('`') {
        return quoted(text).map(|(_, rest)| rest);
    }
    let rest = text.trim_start_matches(is_word);
    (rest.len() < text.len()).then_some(rest)
}

fn after_word(text: &str) -> Option<&str> {
    let rest = text.trim_start_matches(is_word);
    let word = &text[..text.len() - rest.len()];
    let known = if skip_blanks(rest).starts_with('(') { FUNCTIONS } else { KEYWORDS };
    known.iter().any(|name| name.eq_ignore_ascii_case(word)).then_some(rest)
}
