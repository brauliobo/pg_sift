//! Pure-Rust option-text column/relation/schema name rewriter (`src/col/names_text.c`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamesMode {
    Plain,
    Layout,
    Compression,
    Sketches,
    Preagg,
    Heads,
    Connect,
    Scope,
    Pairs,
    ListLookup,
}

#[derive(Clone, Copy, Debug)]
pub struct OptionRef {
    pub option: &'static str,
    pub mode: NamesMode,
    pub auto_prefix: bool,
    pub am: Option<&'static str>,
}

pub(crate) const OPTION_REFS: &[OptionRef] = &[
    OptionRef {
        option: "key_cut",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "key_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "rollup_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "rollup_dims",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "calendar_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "count_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "point_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "point_tid_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "order_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "order_array_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "order_array_group",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "key_order",
        mode: NamesMode::Heads,
        auto_prefix: true,
        am: None,
    },
    OptionRef {
        option: "hll_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "sketches",
        mode: NamesMode::Sketches,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "return_columns",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "track_changes",
        mode: NamesMode::Plain,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "preagg",
        mode: NamesMode::Preagg,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "order_layout",
        mode: NamesMode::Layout,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "compression",
        mode: NamesMode::Compression,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "paths",
        mode: NamesMode::Heads,
        auto_prefix: true,
        am: None,
    },
    OptionRef {
        option: "rollup_leaves",
        mode: NamesMode::Heads,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "rollup",
        mode: NamesMode::Heads,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "buckets",
        mode: NamesMode::Heads,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "skip_index",
        mode: NamesMode::Heads,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "connect",
        mode: NamesMode::Connect,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "scope",
        mode: NamesMode::Scope,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "pairs",
        mode: NamesMode::Pairs,
        auto_prefix: false,
        am: Some("sift_scope"),
    },
    OptionRef {
        option: "list_lookup",
        mode: NamesMode::ListLookup,
        auto_prefix: false,
        am: None,
    },
    OptionRef {
        option: "unnest",
        mode: NamesMode::Heads,
        auto_prefix: false,
        am: Some("sift_preagg"),
    },
    OptionRef {
        option: "measures",
        mode: NamesMode::Heads,
        auto_prefix: true,
        am: Some("sift_scope"),
    },
    OptionRef {
        option: "dims",
        mode: NamesMode::Heads,
        auto_prefix: true,
        am: Some("sift_scope"),
    },
    OptionRef {
        option: "ring_cols",
        mode: NamesMode::Heads,
        auto_prefix: true,
        am: Some("sift_scope"),
    },
];

const OPTION_WORDS: &[&str] = &[
    "auto", "off", "on", "all", "ctid", "none", "default", "asc", "desc",
];
const SYNTAX_WORDS: &[&str] = &[
    "compact", "whole", "kll", "hll", "cube", "rollup", "calendar", "nulls", "first", "last",
];

#[inline]
fn ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || (b & 0x80) != 0
}

#[inline]
pub const fn is_list_mode(mode: NamesMode) -> bool {
    matches!(
        mode,
        NamesMode::Plain
            | NamesMode::Layout
            | NamesMode::Compression
            | NamesMode::Sketches
            | NamesMode::Preagg
            | NamesMode::Heads
    )
}

pub fn find_option_ref(option: &str, amname: Option<&str>) -> Option<&'static OptionRef> {
    OPTION_REFS.iter().find(|r| {
        r.option == option
            && match r.am {
                None => true,
                Some(req) => amname == Some(req),
            }
    })
}

fn listed(words: &[&str], name: &[u8]) -> bool {
    let Ok(s) = core::str::from_utf8(name) else {
        return false;
    };
    words.iter().any(|w| w.eq_ignore_ascii_case(s))
}

struct NameTok {
    start: usize,
    end: usize,
    name: Vec<u8>,
    quoted: bool,
}

fn read_name(text: &[u8], pos: usize) -> NameTok {
    let mut name = Vec::new();
    let mut p = pos;
    let quoted = text.get(p) == Some(&b'"');
    if quoted {
        p += 1;
        while let Some(&b) = text.get(p) {
            if b == b'"' {
                if text.get(p + 1) == Some(&b'"') {
                    name.push(b'"');
                    p += 2;
                    continue;
                }
                p += 1;
                break;
            }
            name.push(b);
            p += 1;
        }
    } else {
        let len = text[p..].iter().take_while(|&&b| ident_char(b)).count();
        name.extend_from_slice(&text[p..p + len]);
        p += len;
    }
    NameTok {
        start: pos,
        end: p,
        name,
        quoted,
    }
}

fn prev_char(text: &[u8], mut pos: usize) -> u8 {
    while pos > 0 && text[pos - 1].is_ascii_whitespace() {
        pos -= 1;
    }
    if pos > 0 { text[pos - 1] } else { 0 }
}

fn skip_space(text: &[u8], pos: usize) -> usize {
    pos + text[pos..]
        .iter()
        .take_while(|b| b.is_ascii_whitespace())
        .count()
}

fn is_word(t: &NameTok) -> bool {
    !t.quoted
        && (listed(OPTION_WORDS, &t.name) || t.name.first().is_some_and(|b| b.is_ascii_digit()))
}

fn is_auto_prefix(text: &[u8], t: &NameTok) -> bool {
    !t.quoted && t.name == b"auto" && text.get(skip_space(text, t.end)) == Some(&b':')
}

fn names_column(
    mode: NamesMode,
    auto_prefix: bool,
    text: &[u8],
    t: &NameTok,
    entry: bool,
    depth: i32,
) -> bool {
    let prev = prev_char(text, t.start);
    let next_pos = skip_space(text, t.end);
    let next_ch = text.get(next_pos).copied().unwrap_or(0);
    if matches!(prev, b'.' | b'>' | b'#' | b'=') {
        return false;
    }
    match mode {
        NamesMode::Plain => !is_word(t),
        NamesMode::Layout => {
            !is_word(t)
                && next_ch != b':'
                && !(!t.quoted
                    && (prev == 0 || prev == b';')
                    && (t.name == b"compact" || t.name == b"whole"))
        }
        NamesMode::Compression => {
            if !entry || depth != 0 {
                return false;
            }
            if next_ch == b'=' {
                return true;
            }
            if next_ch == b':' {
                let after = skip_space(text, next_pos + 1);
                return !text.get(after).is_some_and(|b| b.is_ascii_digit());
            }
            false
        }
        NamesMode::Sketches => depth == 1 && next_ch != b'=',
        NamesMode::Preagg => depth > 0,
        NamesMode::Heads => {
            entry
                && depth == 0
                && !(is_word(t) && next_ch == 0)
                && !(auto_prefix && is_auto_prefix(text, t))
        }
        _ => false,
    }
}

/// Ensures option keywords or syntax words are double-quoted if `pg_quoted == name`.
pub(crate) fn maybe_quote_option_word(name: &[u8], pg_quoted: &[u8]) -> Vec<u8> {
    let fake_tok = NameTok {
        start: 0,
        end: 0,
        name: name.to_vec(),
        quoted: false,
    };
    if pg_quoted == name && (is_word(&fake_tok) || listed(SYNTAX_WORDS, name)) {
        let mut out = Vec::with_capacity(name.len() + 2);
        out.push(b'"');
        out.extend_from_slice(name);
        out.push(b'"');
        out
    } else {
        pg_quoted.to_vec()
    }
}

/// Rewrites occurrences of column `from` to `to` in `text` under `(mode, auto_prefix)`.
/// `quote_fn` supplies PostgreSQL `quote_identifier` bytes for `to`.
pub fn rewrite_names(
    text: &[u8],
    mode: NamesMode,
    auto_prefix: bool,
    from: &[u8],
    to: &[u8],
    mut quote_fn: impl FnMut(&[u8]) -> Vec<u8>,
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() + 16);
    let mut depth = 0i32;
    let mut entry = true;
    let mut changed = false;
    let mut p = 0usize;
    while let Some(&b) = text.get(p) {
        if b != b'"' && !ident_char(b) {
            if matches!(b, b'(' | b'[' | b'{') {
                depth += 1;
            } else if matches!(b, b')' | b']' | b'}') {
                depth -= 1;
            }
            entry = (entry && (b.is_ascii_whitespace() || b == b'+' || b == b':'))
                || (depth == 0 && (b == b',' || b == b';'));
            out.push(b);
            p += 1;
            continue;
        }
        let tok = read_name(text, p);
        let hit = tok.name == from && names_column(mode, auto_prefix, text, &tok, entry, depth);
        entry = entry && auto_prefix && is_auto_prefix(text, &tok);
        if hit {
            let pg_q = quote_fn(to);
            let q = maybe_quote_option_word(to, &pg_q);
            out.extend_from_slice(&q);
        } else {
            out.extend_from_slice(&text[p..tok.end]);
        }
        changed |= hit;
        p = tok.end;
    }
    if changed { Some(out) } else { None }
}
