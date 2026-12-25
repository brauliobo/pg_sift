//! Exact `paths = '...'` option lexer, parser, and canonicalizer matching
//! `src/col/shred/spec.c`.

use sift_host::SiftError;

use crate::hash::sift_term_hash64;
use crate::schema::{
    ColDef, DEFAULT_TEXT_LEN, GroupDef, GroupKind, MAX_COLS, MAX_GROUPS, MAX_SPEC_BYTES, MAX_STEPS,
    MAX_TEXT_LEN, Member, NodeKind, ShredNode, ShredSpec, ShredType,
};

/// Returns `true` if byte `c` is valid in an unquoted path key
/// (`sift_shred_bare_char` in `src/col/shred/shred.h`).
#[inline]
pub const fn is_bare_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// Formats one key segment into canonical flat path syntax, quoting and escaping
/// `"` as `""` when needed (`flat_key` in `src/col/shred/spec.c`).
pub fn push_flat_key(flat: &mut String, key: &str) {
    let bare = !key.is_empty() && key.as_bytes().iter().all(|&b| is_bare_char(b));
    if !flat.is_empty() {
        flat.push('.');
    }
    if bare {
        flat.push_str(key);
    } else {
        flat.push('"');
        for ch in key.chars() {
            if ch == '"' {
                flat.push('"');
            }
            flat.push(ch);
        }
        flat.push('"');
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Tok {
    End,
    Word { text: String, quoted: bool },
    Dot,
    Arrow,
    List,
    Star,
    LBrace,
    RBrace,
    Comma,
    LParen,
    RParen,
}

/// Kind of a single parsed path step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StepKind {
    Key(String),
    List,
    Wild,
}

/// One step of a parsed path with its 1-based byte offset in the input spec.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PathStep {
    pub kind: StepKind,
    pub loc: usize,
}

struct AddState {
    ty: ShredType,
    maxlen: u32,
    explicit_len: bool,
    group: usize,
    collapsed: bool,
    flat: String,
}

/// Configurable parser limits (defaults match `MAX_*` constants in `schema`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SpecLimits {
    pub max_spec_bytes: usize,
    pub max_cols: usize,
    pub max_groups: usize,
    pub max_steps: usize,
    pub max_text_len: u32,
}

impl Default for SpecLimits {
    fn default() -> Self {
        Self {
            max_spec_bytes: MAX_SPEC_BYTES,
            max_cols: MAX_COLS,
            max_groups: MAX_GROUPS,
            max_steps: MAX_STEPS,
            max_text_len: MAX_TEXT_LEN,
        }
    }
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    tok: Tok,
    loc: usize,
    root: ShredNode,
    cols: Vec<ColDef>,
    groups: Vec<GroupDef>,
    one_level: bool,
    limits: SpecLimits,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, one_level: bool, limits: SpecLimits) -> Self {
        let root_group = GroupDef {
            name: String::new(),
            kind: GroupKind::Root,
            parent: None,
            cols: Vec::new(),
            children: Vec::new(),
        };
        Self {
            src: src.as_bytes(),
            pos: 0,
            tok: Tok::End,
            loc: 1,
            root: ShredNode::new(NodeKind::Obj, 0),
            cols: Vec::new(),
            groups: vec![root_group],
            one_level,
            limits,
        }
    }

    fn syntax_err(loc: usize, msg: impl core::fmt::Display) -> SiftError {
        SiftError::Syntax {
            msg: format!("sift shred paths: {msg} at position {loc}"),
        }
    }

    fn invalid_err(loc: usize, msg: impl core::fmt::Display) -> SiftError {
        SiftError::invalid(format!("sift shred paths: {msg} at position {loc}"))
    }

    fn limit_err(loc: usize, msg: impl core::fmt::Display, hint: &str) -> SiftError {
        SiftError::limit(format!("sift shred paths: {msg} at position {loc}"), hint)
    }

    fn lex(&mut self) -> Result<(), SiftError> {
        let s = self.src;
        let mut p = self.pos;

        while p < s.len() && matches!(s[p], b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        self.loc = p + 1;

        if p >= s.len() {
            self.tok = Tok::End;
            self.pos = p;
            return Ok(());
        }

        match s[p] {
            b',' => {
                self.tok = Tok::Comma;
                p += 1;
            }
            b'{' => {
                self.tok = Tok::LBrace;
                p += 1;
            }
            b'}' => {
                self.tok = Tok::RBrace;
                p += 1;
            }
            b'(' => {
                self.tok = Tok::LParen;
                p += 1;
            }
            b')' => {
                self.tok = Tok::RParen;
                p += 1;
            }
            b'*' => {
                self.tok = Tok::Star;
                p += 1;
            }
            b'.' => {
                self.tok = Tok::Dot;
                p += 1;
            }
            b'-' => {
                if s.get(p + 1) != Some(&b'>') {
                    return Err(Self::syntax_err(
                        p + 1,
                        "unexpected \"-\" (a separator is \".\" or \"->\"; quote keys that contain it)",
                    ));
                }
                self.tok = Tok::Arrow;
                p += 2;
            }
            b'[' => {
                p += 1;
                while p < s.len() && matches!(s[p], b' ' | b'\t') {
                    p += 1;
                }
                if s.get(p) != Some(&b']') {
                    return Err(Self::syntax_err(self.loc, "expected \"[]\""));
                }
                self.tok = Tok::List;
                p += 1;
            }
            b'"' => {
                let mut bytes = Vec::new();
                p += 1;
                loop {
                    if p >= s.len() {
                        return Err(Self::syntax_err(self.loc, "unterminated quoted key"));
                    }
                    if s[p] == b'"' {
                        if s.get(p + 1) != Some(&b'"') {
                            break;
                        }
                        p += 1;
                    }
                    bytes.push(s[p]);
                    p += 1;
                }
                p += 1;
                if bytes.is_empty() {
                    return Err(Self::syntax_err(self.loc, "empty key"));
                }
                let text = String::from_utf8(bytes).map_err(|_| SiftError::Encoding {
                    msg: format!(
                        "sift shred paths: invalid UTF-8 in quoted key at position {}",
                        self.loc
                    ),
                })?;
                self.tok = Tok::Word { text, quoted: true };
            }
            b => {
                if !is_bare_char(b) {
                    return Err(Self::syntax_err(
                        p + 1,
                        format!("unexpected character \"{}\"", char::from(b)),
                    ));
                }
                let start = p;
                while p < s.len() && is_bare_char(s[p]) {
                    p += 1;
                }
                let text = core::str::from_utf8(&s[start..p])
                    .map_err(|_| SiftError::Encoding {
                        msg: format!(
                            "sift shred paths: invalid UTF-8 key at position {}",
                            self.loc
                        ),
                    })?
                    .to_owned();
                self.tok = Tok::Word {
                    text,
                    quoted: false,
                };
            }
        }
        self.pos = p;
        Ok(())
    }

    fn expect_word(&self, what: &str) -> Result<String, SiftError> {
        match &self.tok {
            Tok::Word { text, .. } => Ok(text.clone()),
            _ => Err(Self::syntax_err(self.loc, format!("expected {what}"))),
        }
    }

    fn parse_path(&mut self, st: &mut Vec<PathStep>, mut relative: bool) -> Result<(), SiftError> {
        let mut first = true;
        loop {
            if st.len() >= self.limits.max_steps {
                return Err(Self::limit_err(
                    self.loc,
                    format!("a path has at most {} steps", self.limits.max_steps),
                    "Shorten the path to at most 16 steps.",
                ));
            }
            let loc = self.loc;
            if self.tok == Tok::Star && (relative || !first) {
                st.push(PathStep {
                    kind: StepKind::Wild,
                    loc,
                });
            } else {
                let key = self.expect_word(if first && !relative {
                    "a key at the start of a path"
                } else {
                    "a key"
                })?;
                st.push(PathStep {
                    kind: StepKind::Key(key),
                    loc,
                });
            }
            self.lex()?;
            while self.tok == Tok::List {
                if st.len() >= self.limits.max_steps {
                    return Err(Self::limit_err(
                        self.loc,
                        format!("a path has at most {} steps", self.limits.max_steps),
                        "Shorten the path to at most 16 steps.",
                    ));
                }
                st.push(PathStep {
                    kind: StepKind::List,
                    loc: self.loc,
                });
                self.lex()?;
            }
            if self.tok != Tok::Dot && self.tok != Tok::Arrow {
                return Ok(());
            }
            let was_dot = self.tok == Tok::Dot;
            self.lex()?;
            // Support optional `.` before `{...}` right after `[]` or `*`
            // (e.g. both `doc.items[]{a text}` and `doc.items[].{a text}`).
            if was_dot
                && self.tok == Tok::LBrace
                && st
                    .last()
                    .is_some_and(|s| !matches!(s.kind, StepKind::Key(_)))
            {
                return Ok(());
            }
            relative = true;
            first = false;
        }
    }

    fn parse_type(&mut self, a: &mut AddState) -> Result<(), SiftError> {
        let (word, quoted) = match &self.tok {
            Tok::Word { text, quoted } => (text.clone(), *quoted),
            _ => {
                return Err(Self::syntax_err(
                    self.loc,
                    "expected a type after the path (bool, int2, int4, int8, float4, float8, text or astext)",
                ));
            }
        };
        if quoted {
            return Err(Self::syntax_err(
                self.loc,
                "expected a type after the path (bool, int2, int4, int8, float4, float8, text or astext)",
            ));
        }

        let Some(ty) = ShredType::from_type_name(&word) else {
            return Err(Self::syntax_err(
                self.loc,
                format!(
                    "unknown type \"{word}\" (bool, int2, int4, int8, float4, float8, text or astext)"
                ),
            ));
        };
        a.ty = ty;
        a.maxlen = if ty.is_textual() { DEFAULT_TEXT_LEN } else { 0 };
        a.explicit_len = false;
        self.lex()?;

        if word.eq_ignore_ascii_case("double")
            && matches!(&self.tok, Tok::Word { text, .. } if text.eq_ignore_ascii_case("precision"))
        {
            self.lex()?;
        }

        if ty.is_textual() && self.tok == Tok::LParen {
            self.lex()?;
            let loc = self.loc;
            let num_word = self.expect_word("the length in bytes")?;
            let mut v = 0u64;
            let max_text = u64::from(self.limits.max_text_len);
            for b in num_word.bytes() {
                if !b.is_ascii_digit() || v > max_text {
                    return Err(Self::syntax_err(
                        loc,
                        "the length of a text is a number of bytes",
                    ));
                }
                v = v * 10 + u64::from(b - b'0');
            }
            if v < 1 || v > max_text {
                return Err(Self::invalid_err(
                    loc,
                    format!("the length of a text is between 1 and {max_text} bytes"),
                ));
            }
            a.maxlen = v as u32;
            a.explicit_len = true;
            self.lex()?;
            if self.tok != Tok::RParen {
                return Err(Self::syntax_err(self.loc, "expected \")\""));
            }
            self.lex()?;
        }
        Ok(())
    }

    fn parse_items(&mut self, prefix: &[PathStep]) -> Result<(), SiftError> {
        loop {
            let mut st = prefix.to_vec();
            self.parse_path(&mut st, !prefix.is_empty())?;
            if self.tok == Tok::LBrace {
                if matches!(st.last().map(|s| &s.kind), Some(StepKind::Key(_)) | None) {
                    return Err(Self::syntax_err(
                        self.loc,
                        "a group of keys needs an array (key[]) or a wildcard (key.*) before it",
                    ));
                }
                self.lex()?;
                self.parse_items(&st)?;
                if self.tok != Tok::RBrace {
                    return Err(Self::syntax_err(self.loc, "expected \"}\""));
                }
                self.lex()?;
            } else {
                let keep = if self.one_level {
                    one_level_steps(&st)
                } else {
                    st.len()
                };
                let mut a = AddState {
                    ty: ShredType::Bool,
                    maxlen: 0,
                    explicit_len: false,
                    group: 0,
                    collapsed: keep != st.len(),
                    flat: String::new(),
                };
                self.parse_type(&mut a)?;
                if a.collapsed {
                    a.ty = ShredType::AsText;
                    a.maxlen = DEFAULT_TEXT_LEN;
                    a.explicit_len = false;
                }
                if keep > 0 {
                    add_path(
                        &mut self.root,
                        &mut self.cols,
                        &mut self.groups,
                        &st[..keep],
                        &mut a,
                        self.limits,
                    )?;
                }
            }
            if self.tok != Tok::Comma {
                return Ok(());
            }
            self.lex()?;
        }
    }
}

fn kind_before(next: Option<&PathStep>) -> NodeKind {
    match next.map(|s| &s.kind) {
        None => NodeKind::Leaf,
        Some(StepKind::List) => NodeKind::List,
        Some(StepKind::Wild) => NodeKind::Map,
        Some(StepKind::Key(_)) => NodeKind::Obj,
    }
}

fn one_level_steps(st: &[PathStep]) -> usize {
    let mut groups = 0usize;
    for (i, s) in st.iter().enumerate() {
        if !matches!(s.kind, StepKind::Key(_)) {
            groups += 1;
            if groups == 2 {
                return if i > 0 && matches!(st[i - 1].kind, StepKind::Key(_)) {
                    i
                } else {
                    0
                };
            }
        }
    }
    st.len()
}

fn child_at(
    slot: &mut Option<ShredNode>,
    cols: &mut Vec<ColDef>,
    groups: &mut Vec<GroupDef>,
    kind: NodeKind,
    a: &AddState,
    at: &PathStep,
    limits: SpecLimits,
) -> Result<(), SiftError> {
    if let Some(existing) = slot.as_ref() {
        if existing.kind == NodeKind::Leaf && kind == NodeKind::Leaf && a.collapsed {
            return Ok(());
        }
        if existing.kind == NodeKind::Leaf && kind == NodeKind::Leaf {
            return Err(Parser::invalid_err(
                at.loc,
                format!("path \"{}\" is declared twice", a.flat),
            ));
        }
        if existing.kind != kind {
            return Err(Parser::invalid_err(
                at.loc,
                format!(
                    "path \"{}\" is used as {} and as {}",
                    a.flat,
                    existing.kind.noun(),
                    kind.noun()
                ),
            ));
        }
        return Ok(());
    }

    let mut n = ShredNode::new(kind, a.group);
    match kind {
        NodeKind::Leaf => {
            if cols.len() >= limits.max_cols {
                return Err(Parser::limit_err(
                    at.loc,
                    format!("more than {} columns", limits.max_cols),
                    "Declare fewer paths, or use a wildcard path.",
                ));
            }
            let col_idx = cols.len();
            cols.push(ColDef {
                name: a.flat.clone(),
                ty: a.ty,
                group: a.group,
                maxlen: a.maxlen,
                explicit_len: a.explicit_len,
            });
            n.col = col_idx;
            n.ty = a.ty;
            n.maxlen = a.maxlen;
        }
        NodeKind::List | NodeKind::Map => {
            if groups.len() >= limits.max_groups {
                return Err(Parser::limit_err(
                    at.loc,
                    format!(
                        "more than {} arrays and wildcards",
                        limits.max_groups.saturating_sub(1)
                    ),
                    "Declare fewer nested arrays or wildcards.",
                ));
            }
            let mut gname = a.flat.clone();
            gname.push_str(if kind == NodeKind::List { "[]" } else { ".*" });
            let gidx = groups.len();
            groups.push(GroupDef {
                name: gname,
                kind: if kind == NodeKind::List {
                    GroupKind::List
                } else {
                    GroupKind::Map
                },
                parent: Some(a.group),
                cols: Vec::new(),
                children: Vec::new(),
            });
            n.pgroup = a.group;
            n.group = gidx;
        }
        NodeKind::Obj => {}
    }
    *slot = Some(n);
    Ok(())
}

fn add_path(
    root: &mut ShredNode,
    cols: &mut Vec<ColDef>,
    groups: &mut Vec<GroupDef>,
    st: &[PathStep],
    a: &mut AddState,
    limits: SpecLimits,
) -> Result<(), SiftError> {
    let mut cur = root;
    for i in 0..st.len() {
        let s = &st[i];
        let want = kind_before(st.get(i + 1));
        match &s.kind {
            StepKind::Key(key) => {
                if cur.kind != NodeKind::Obj {
                    return Err(Parser::invalid_err(
                        s.loc,
                        format!("a key cannot follow \"{}\"", a.flat),
                    ));
                }
                push_flat_key(&mut a.flat, key);
                let idx = match cur.find_member_index(key.as_bytes()) {
                    Ok(existing) => existing,
                    Err(insert_pos) => {
                        let placeholder = ShredNode::new(want, a.group);
                        let mut slot = None;
                        child_at(&mut slot, cols, groups, want, a, s, limits)?;
                        let created = slot.unwrap_or(placeholder);
                        cur.members.insert(
                            insert_pos,
                            Member {
                                key: key.clone(),
                                node: created,
                            },
                        );
                        cur = &mut cur.members[insert_pos].node;
                        if cur.kind == NodeKind::Obj {
                            a.group = cur.group;
                        }
                        continue;
                    }
                };
                // Member already exists: validate kind/duplicate via child_at semantics.
                let existing = &mut cur.members[idx].node;
                if existing.kind == NodeKind::Leaf && want == NodeKind::Leaf && a.collapsed {
                    // Collapsed one-level duplicate is allowed.
                } else if existing.kind == NodeKind::Leaf && want == NodeKind::Leaf {
                    return Err(Parser::invalid_err(
                        s.loc,
                        format!("path \"{}\" is declared twice", a.flat),
                    ));
                } else if existing.kind != want {
                    return Err(Parser::invalid_err(
                        s.loc,
                        format!(
                            "path \"{}\" is used as {} and as {}",
                            a.flat,
                            existing.kind.noun(),
                            want.noun()
                        ),
                    ));
                }
                cur = existing;
            }
            StepKind::List | StepKind::Wild => {
                a.flat.push_str(if matches!(s.kind, StepKind::List) {
                    "[]"
                } else {
                    ".*"
                });
                a.group = cur.group;
                let mut slot = cur.elem.take().map(|b| *b);
                child_at(&mut slot, cols, groups, want, a, s, limits)?;
                cur.elem = slot.map(Box::new);
                cur = cur
                    .elem
                    .as_deref_mut()
                    .ok_or_else(|| SiftError::Invariant {
                        msg: "just-inserted list/map elem missing".to_owned(),
                    })?;
            }
        }
        if cur.kind == NodeKind::Obj {
            a.group = cur.group;
        }
    }
    Ok(())
}

fn parse_spec_impl(
    text: &str,
    one_level: bool,
    limits: SpecLimits,
) -> Result<ShredSpec, SiftError> {
    if text.len() > limits.max_spec_bytes {
        return Err(SiftError::limit(
            format!(
                "sift shred paths: the spec has more than {} bytes",
                limits.max_spec_bytes
            ),
            "Declare fewer paths, or a wildcard path for the keys of an object.",
        ));
    }

    let mut p = Parser::new(text, one_level, limits);
    p.lex()?;
    p.parse_items(&[])?;
    if p.tok != Tok::End {
        return Err(Parser::syntax_err(
            p.loc,
            "expected \",\" or the end of the paths",
        ));
    }

    // Wire up each group's direct columns and child groups.
    for (c_idx, col) in p.cols.iter().enumerate() {
        p.groups[col.group].cols.push(c_idx);
    }
    for g_idx in 1..p.groups.len() {
        if let Some(parent) = p.groups[g_idx].parent {
            p.groups[parent].children.push(g_idx);
        }
    }

    let mut canonical = String::new();
    for (i, col) in p.cols.iter().enumerate() {
        if i > 0 {
            canonical.push_str(", ");
        }
        canonical.push_str(&col.name);
        canonical.push(' ');
        canonical.push_str(col.ty.canonical_name());
        if col.explicit_len {
            use core::fmt::Write as _;
            let _ = write!(canonical, "({})", col.maxlen);
        }
    }
    let fingerprint = sift_term_hash64(canonical.as_bytes());

    Ok(ShredSpec {
        cols: p.cols,
        groups: p.groups,
        canonical,
        fingerprint,
        root: p.root,
    })
}

/// Parses and validates a `paths = '...'` option string with explicit parser limits.
pub fn parse_spec_with_limits(
    text: &str,
    one_level: bool,
    limits: SpecLimits,
) -> Result<ShredSpec, SiftError> {
    parse_spec_impl(text, one_level, limits)
}

/// Parses and validates a `paths = '...'` option string (`sift_shred_spec_parse`).
pub fn parse_spec(text: &str) -> Result<ShredSpec, SiftError> {
    parse_spec_impl(text, false, SpecLimits::default())
}

/// Parses a `paths = '...'` spec with one-level collapse (`sift_shred_spec_parse_one_level`):
/// paths inside nested arrays/wildcards collapse to an `astext` leaf on the member holding
/// the second array/wildcard.
pub fn parse_spec_one_level(text: &str) -> Result<ShredSpec, SiftError> {
    parse_spec_impl(text, true, SpecLimits::default())
}
