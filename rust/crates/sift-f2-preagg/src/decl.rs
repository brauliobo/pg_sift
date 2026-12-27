//! Safe preagg reloption declaration parser (`preagg`, `buckets`, `[c0, c1]` cuts)
//! and cube declaration predicates (`src/col/f2/preagg/decl.c`).

use crate::path::{ColKind, ColSchema, bucket_check};
use crate::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS};

pub(crate) const SIFT_PREAGG_MAX_RLEAVES: usize = 16;
use sift_abi::format::SIFT_PCUBE_KIND;

/// Pure-Rust representation of `SiftPreaggDecl`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreaggDecl {
    pub dims: Vec<i32>,
    pub meas: Vec<i32>,
    pub dist: Vec<i32>,
    pub rdims: Vec<i32>,
    pub rmeas: Vec<i32>,
    pub bleaf: Vec<i32>,
    pub bcut: Vec<[f64; 2]>,
}

/// Configurable per-clause limits mirroring C GUCs.
#[derive(Copy, Clone, Debug)]
pub struct DeclLimits {
    pub max_dims: usize,
    pub max_meas: usize,
    pub max_rleaves: usize,
}

impl Default for DeclLimits {
    fn default() -> Self {
        Self {
            max_dims: SIFT_PREAGG_MAX_DIMS,
            max_meas: SIFT_PREAGG_MAX_MEAS,
            max_rleaves: SIFT_PREAGG_MAX_RLEAVES,
        }
    }
}

struct Cur<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn new(s: &'a [u8]) -> Self {
        Self { s, pos: 0 }
    }

    fn peek(&self) -> u8 {
        self.s.get(self.pos).copied().unwrap_or(0)
    }

    fn rest(&self) -> &'a [u8] {
        &self.s[self.pos..]
    }

    fn skip_ws(&mut self) {
        while self.pos < self.s.len() && self.s[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn eat(&mut self, ch: u8) -> bool {
        self.skip_ws();
        if self.peek() != ch {
            return false;
        }
        self.pos += 1;
        true
    }

    fn word(&mut self, w: &[u8]) -> bool {
        self.skip_ws();
        let rem = self.rest();
        if rem.len() < w.len() || !rem[..w.len()].eq_ignore_ascii_case(w) {
            return false;
        }
        let next = rem.get(w.len()).copied().unwrap_or(0);
        if next.is_ascii_alphanumeric() || next == b'_' {
            return false;
        }
        self.pos += w.len();
        true
    }

    fn take_name(&mut self) -> Result<String, &'static str> {
        self.skip_ws();
        let mut out = Vec::new();
        let mut head = 0usize;
        if self.peek() == b'"' {
            self.pos += 1;
            loop {
                let b = self.peek();
                if b == 0 {
                    return Err("a quoted column name is not closed");
                }
                if b == b'"' {
                    if self.s.get(self.pos + 1).copied() == Some(b'"') {
                        out.push(b'"');
                        self.pos += 2;
                        continue;
                    }
                    self.pos += 1;
                    break;
                }
                out.push(b);
                self.pos += 1;
            }
            head = out.len();
        }
        while self.pos < self.s.len() && !matches!(self.s[self.pos], b':' | b',' | b';' | b')') {
            out.push(self.s[self.pos]);
            self.pos += 1;
        }
        while out.len() > head && out[out.len() - 1].is_ascii_whitespace() {
            out.pop();
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

/// Returns true iff `s` consists solely of ASCII word `w` surrounded by optional whitespace.
pub(crate) fn only_word(s: &[u8], w: &[u8]) -> bool {
    let mut c = Cur::new(s);
    if !c.word(w) {
        return false;
    }
    c.skip_ws();
    c.pos == c.s.len()
}

/// Returns true iff the `preagg` option string is `"off"`.
pub fn decl_disabled(opt: &[u8]) -> bool {
    only_word(opt, b"off")
}

fn find_scalar_leaf(s: &ColSchema, name: &str) -> Option<i32> {
    s.cols.iter().enumerate().find_map(|(i, d)| {
        (d.parent.is_none()
            && d.lane == 0
            && d.kind == ColKind::Scalar
            && !d.has_path()
            && d.name == name)
            .then_some(i as i32)
    })
}

fn find_elem_leaf(s: &ColSchema, name: &str) -> Option<i32> {
    s.cols.iter().enumerate().find_map(|(i, d)| {
        (d.parent.is_some()
            && d.lane == 0
            && d.kind == ColKind::Scalar
            && d.path.as_deref() == Some(name))
        .then_some(i as i32)
    })
}

fn find_path_leaf(s: &ColSchema, name: &str) -> Option<i32> {
    s.cols.iter().enumerate().find_map(|(i, d)| {
        (d.parent.is_none()
            && d.lane == 0
            && d.kind == ColKind::Scalar
            && d.has_path()
            && d.path.as_deref() == Some(name))
        .then_some(i as i32)
    })
}

#[allow(clippy::too_many_arguments)]
fn add_leaf(
    schema: Option<&ColSchema>,
    strict: bool,
    elem: bool,
    name: &str,
    dst: &mut Vec<i32>,
    max: usize,
    what: &str,
) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("a cube {what} name is missing"));
    }
    let Some(s) = schema else {
        return Ok(());
    };
    let mut leaf = if elem {
        find_elem_leaf(s, name)
    } else {
        find_scalar_leaf(s, name)
    };
    if !elem && leaf.is_none() {
        leaf = find_path_leaf(s, name);
    }
    let Some(leaf_idx) = leaf else {
        return if strict {
            Err(format!(
                "cube {what} \"{name}\" is not a column of the relation"
            ))
        } else {
            Ok(())
        };
    };
    if dst.contains(&leaf_idx) {
        return Ok(());
    }
    if dst.len() >= max {
        return Err(format!("a cube holds at most {max} {what}s"));
    }
    dst.push(leaf_idx);
    Ok(())
}

fn distinct_clause(
    c: &mut Cur<'_>,
    schema: Option<&ColSchema>,
    strict: bool,
    decl: &mut PreaggDecl,
) -> Result<(), String> {
    loop {
        let name = c.take_name().map_err(str::to_owned)?;
        add_leaf(
            schema,
            strict,
            false,
            &name,
            &mut decl.dist,
            SIFT_PREAGG_MAX_DIST,
            "distinct column",
        )?;
        if !c.eat(b',') {
            break;
        }
    }
    if c.eat(b')') {
        Ok(())
    } else {
        Err("expected ) at the end of distinct(...)".to_owned())
    }
}

fn cube_clause(
    c: &mut Cur<'_>,
    schema: Option<&ColSchema>,
    strict: bool,
    limits: DeclLimits,
    decl: &mut PreaggDecl,
) -> Result<(), String> {
    loop {
        let mut dist_cur = Cur { s: c.s, pos: c.pos };
        if dist_cur.word(b"distinct") && dist_cur.eat(b'(') {
            c.pos = dist_cur.pos;
            distinct_clause(c, schema, strict, decl)?;
            let more = c.eat(b';') || c.eat(b',');
            if !more {
                break;
            }
            continue;
        }
        let dim = c.take_name().map_err(str::to_owned)?;
        add_leaf(
            schema,
            strict,
            false,
            &dim,
            &mut decl.dims,
            limits.max_dims,
            "dimension",
        )?;
        let mut measures = false;
        let mut again = c.eat(b':');
        while again {
            let m = c.take_name().map_err(str::to_owned)?;
            measures = true;
            add_leaf(
                schema,
                strict,
                false,
                &m,
                &mut decl.meas,
                limits.max_meas,
                "measure",
            )?;
            again = c.eat(b',');
        }
        let more = c.eat(b';') || (!measures && c.eat(b','));
        if !more {
            break;
        }
    }
    if c.eat(b')') {
        Ok(())
    } else {
        Err("expected ) at the end of cube(...)".to_owned())
    }
}

fn rollup_clause(
    c: &mut Cur<'_>,
    schema: Option<&ColSchema>,
    limits: DeclLimits,
    decl: &mut PreaggDecl,
) -> Result<(), String> {
    loop {
        loop {
            let dim = c.take_name().map_err(str::to_owned)?;
            add_leaf(
                schema,
                false,
                true,
                &dim,
                &mut decl.rdims,
                limits.max_rleaves,
                "dimension",
            )?;
            if !c.eat(b',') {
                break;
            }
        }
        let mut again = c.eat(b':');
        while again {
            let m = c.take_name().map_err(str::to_owned)?;
            add_leaf(
                schema,
                false,
                true,
                &m,
                &mut decl.rmeas,
                limits.max_rleaves,
                "measure",
            )?;
            again = c.eat(b',');
        }
        if !c.eat(b';') {
            break;
        }
    }
    if c.eat(b')') {
        Ok(())
    } else {
        Err("expected ) at the end of rollup(...)".to_owned())
    }
}

fn skip_clause(c: &mut Cur<'_>, what: &str) -> Result<(), String> {
    if !c.eat(b'(') {
        return Err(format!("expected ( after {what}"));
    }
    let mut quoted = false;
    while c.pos < c.s.len() {
        let ch = c.s[c.pos];
        if ch == b'"' {
            quoted = !quoted;
        } else if ch == b')' && !quoted {
            c.pos += 1;
            return Ok(());
        }
        c.pos += 1;
    }
    Err(format!("expected ) at the end of {what}(...)"))
}

/// Parses a finite decimal/scientific floating-point prefix from `s[*pos..]`.
pub(crate) fn parse_finite_number(s: &[u8], pos: &mut usize) -> Option<f64> {
    while *pos < s.len() && s[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    let start = *pos;
    let mut i = start;
    if i < s.len() && matches!(s[i], b'+' | b'-') {
        i += 1;
    }
    let mut saw_digit = false;
    while i < s.len() && s[i].is_ascii_digit() {
        saw_digit = true;
        i += 1;
    }
    if i < s.len() && s[i] == b'.' {
        i += 1;
        while i < s.len() && s[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
    }
    if !saw_digit {
        return None;
    }
    if i < s.len() && matches!(s[i], b'e' | b'E') {
        let exp_start = i;
        i += 1;
        if i < s.len() && matches!(s[i], b'+' | b'-') {
            i += 1;
        }
        let mut exp_digits = false;
        while i < s.len() && s[i].is_ascii_digit() {
            exp_digits = true;
            i += 1;
        }
        if !exp_digits {
            i = exp_start;
        }
    }
    let text = core::str::from_utf8(&s[start..i]).ok()?;
    let v: f64 = text.parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    *pos = i;
    Some(v)
}

/// Parses `[c0, c1]` finite ascending bucket cuts from `bytes[*pos..]`.
pub fn parse_cuts(bytes: &[u8], pos: &mut usize) -> Result<[f64; 2], &'static str> {
    let eat = |p: &mut usize, ch: u8| -> bool {
        while *p < bytes.len() && bytes[*p].is_ascii_whitespace() {
            *p += 1;
        }
        if *p < bytes.len() && bytes[*p] == ch {
            *p += 1;
            true
        } else {
            false
        }
    };
    let syntax_err = "expected [c0, c1] of two finite numbers after the leaf";
    let mut cuts = [0.0f64; 2];
    for (idx, delim) in (*b"[,").into_iter().enumerate() {
        if !eat(pos, delim) {
            return Err(syntax_err);
        }
        cuts[idx] = parse_finite_number(bytes, pos).ok_or(syntax_err)?;
    }
    if !eat(pos, b']') {
        return Err(syntax_err);
    }
    if cuts[0] < cuts[1] {
        Ok(cuts)
    } else {
        Err("the first cut must be below the second")
    }
}

/// Parses a `preagg` reloption declaration string (`sift_preagg_decl_parse`).
/// Returns `(decl, is_off)` on success or a human-readable error message.
pub fn parse_decl(
    opt: &[u8],
    schema: Option<&ColSchema>,
    strict: bool,
    limits: DeclLimits,
) -> Result<(PreaggDecl, bool), String> {
    let mut decl = PreaggDecl::default();
    let mut c = Cur::new(opt);
    c.skip_ws();
    if c.pos == c.s.len() || only_word(c.rest(), b"default") || only_word(c.rest(), b"basic") {
        return Ok((decl, false));
    }
    if decl_disabled(opt) {
        return Ok((decl, true));
    }
    let mut c = Cur::new(opt);
    loop {
        if c.word(b"cube") {
            if c.eat(b'(') {
                cube_clause(&mut c, schema, strict, limits, &mut decl)?;
            } else {
                return Err("expected ( after cube".to_owned());
            }
        } else if c.word(b"rollup") {
            if c.eat(b'(') {
                rollup_clause(&mut c, schema, limits, &mut decl)?;
            } else {
                return Err("expected ( after rollup".to_owned());
            }
        } else if c.word(b"calendar") {
            skip_clause(&mut c, "calendar")?;
        } else {
            let tail = String::from_utf8_lossy(c.rest());
            return Err(format!(
                "expected basic, off, cube(...), rollup(...) or calendar(...), got \"{tail}\""
            ));
        }
        if !c.eat(b',') {
            let _ = c.eat(b';');
        }
        c.skip_ws();
        if c.pos >= c.s.len() {
            break;
        }
    }
    Ok((decl, false))
}

/// Parses a `buckets` reloption string (`sift_preagg_buckets_parse`).
pub fn parse_buckets(
    opt: &[u8],
    schema: Option<&ColSchema>,
    strict: bool,
    max_rleaves: usize,
) -> Result<(Vec<i32>, Vec<[f64; 2]>), String> {
    let mut bleaf = Vec::new();
    let mut bcut = Vec::new();
    let mut c = Cur::new(opt);
    c.skip_ws();
    while c.pos < c.s.len() {
        let name = c.take_name().map_err(str::to_owned)?;
        if name.is_empty() {
            return Err("a bucket leaf name is missing".to_owned());
        }
        if !c.eat(b':') {
            return Err(format!("expected : after bucket leaf \"{name}\""));
        }
        let cuts = parse_cuts(opt, &mut c.pos).map_err(str::to_owned)?;
        let mut leaf = None;
        if let Some(s) = schema {
            leaf = find_elem_leaf(s, &name)
                .or_else(|| find_scalar_leaf(s, &name))
                .or_else(|| find_path_leaf(s, &name));
            if let Some(idx) = leaf {
                bucket_check(&s.cols[idx as usize], &name, cuts).map_err(|e| e.to_string())?;
            } else if strict {
                return Err(format!(
                    "bucket leaf \"{name}\" is not a leaf of the elements of a map or a list"
                ));
            }
        }
        if let Some(idx) = leaf {
            if bleaf.contains(&idx) {
                return Err(format!("bucket leaf \"{name}\" is named twice"));
            }
            if bleaf.len() >= max_rleaves {
                return Err(format!("at most {max_rleaves} bucket leaves"));
            }
            bleaf.push(idx);
            bcut.push(cuts);
        }
        if !c.eat(b';') {
            c.skip_ws();
            if c.pos < c.s.len() {
                let tail = String::from_utf8_lossy(c.rest());
                return Err(format!("expected ; between bucket entries, got \"{tail}\""));
            }
        }
    }
    Ok((bleaf, bcut))
}

/// Checks whether a cube with `(flags, bin_meas, dim_leaves)` was declared (`sift_preagg_cube_declared`).
pub fn is_cube_declared(
    ndims: i32,
    ndist: i32,
    rdims: &[i32],
    nbuckets: i32,
    cube_flags: u8,
    bin_meas: u8,
    cube_dim_leaves: &[u16],
) -> bool {
    let kind = cube_flags & SIFT_PCUBE_KIND;
    if bin_meas != 0 && nbuckets > 0 {
        return true;
    }
    if kind != 0 && kind != SIFT_PCUBE_KIND {
        return false;
    }
    if kind == 0 {
        return ndims > 0 || ndist > 0;
    }
    for &dl in cube_dim_leaves {
        if !rdims.contains(&i32::from(dl)) {
            return false;
        }
    }
    !cube_dim_leaves.is_empty()
}
