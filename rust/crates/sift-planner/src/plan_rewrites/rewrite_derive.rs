//! Safe-Rust derivation compilation (`date_trunc`, `SVD_URL_HOST`, `SVD_EXTRACT`,
//! `SVD_CASE_STR`, `SVD_ARITH`, `SVD_STRLEN`, `SVD_NUM_EXPR`) and `SiftAggSpec`
//! derivation packing and unpacking.

use super::{
    DATEOID, FN_DATE_TIMESTAMP, FN_DATE_TIMESTAMPTZ, FN_DATE_TRUNC_TS, FN_DATE_TRUNC_TSTZ, FN_FLOAT8_INT2,
    FN_FLOAT8_INT4, FN_FLOAT8_INT8, FN_FLOAT8_MI, FN_FLOAT8_MUL, FN_FLOAT8_PL, FN_TIMESTAMP_DATE, FN_TIMESTAMPTZ_DATE,
    NT_CONST, NT_FUNC, NT_OP, TIMESTAMPOID,
    rewrite::{
        ExprHost, SAGG_C_I32, SAGG_C_TEXT, SIFT_AGG_ELSE_BYTES, SIFT_ARITH_ADD, SIFT_ARITH_COL, SIFT_ARITH_CONST,
        SIFT_ARITH_MUL, SIFT_ARITH_SUB, SVD_ARITH, SVD_CASE_STR, SVD_EXTRACT, SVD_STRLEN, SVD_URL_HOST, func_named,
        op_name, tag,
    },
};
use crate::runtime_layout::SIFT_DATEBIN_DAY;
use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, INT8OID};
use sift_plan_ir::query::records::Handle;

const URL_HOST_PATTERN: &[u8] = b"^https?://(?:www\\.)?([^/]+)/.*$";

/// Pure-Rust representation of `SiftAggCol` for derivation compilation & packing.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DeriveCol {
    pub attno: i32,
    pub typid: u32,
    pub src: i32,
    pub slot: i32,
    pub scale: i32,
    pub jleaf: i32,
    pub jflags: i32,
}

/// Pure-Rust representation of `SiftAggDerive`.
#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct DeriveEntry {
    pub kind: i32,
    pub src: DeriveCol,
    pub ncond: i32,
    pub else_len: i32,
    pub utf8: i32,
    pub aux: i64,
    pub cond: Vec<DeriveCol>,
    pub cval: Vec<i64>,
    pub else_bytes: [u8; SIFT_AGG_ELSE_BYTES],
}

/// Pure-Rust representation of `SiftAggTopKItem`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct SortItemSpec {
    pub pos: i32,
    pub sortop: u32,
    pub collid: u32,
    pub nulls_first: i32,
}

/// Pure-Rust representation of `SiftAggSpec` fields packed by `sift_agg_derive_pack`.
#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct DerivePackSpec {
    pub derives: Vec<DeriveEntry>,
    pub key_derives: Vec<i32>,
    pub agg_derives: Vec<i32>,
    pub fcol_derives: Vec<i32>,
    pub affine: i32,
    pub aff_type: u32,
    pub aff_lo: i64,
    pub aff_hi: i64,
    pub rows: i32,
    pub groups_est: u32,
    pub topk: u32,
    pub topk_ties: i32,
    pub rows_unbounded: i32,
    pub topk_items: Vec<SortItemSpec>,
    pub outs: Vec<(i32, i32)>,
    pub lock_k: u32,
    pub having: i32,
    pub ord_items: Vec<SortItemSpec>,
}

fn push_i64(out: &mut Vec<i32>, v: i64) {
    let u = v as u64;
    out.push(u as u32 as i32);
    out.push((u >> 32) as u32 as i32);
}

fn read_i64(ints: &[i32], at: usize) -> i64 {
    let lo = u64::from(ints[at] as u32);
    let hi = u64::from(ints[at + 1] as u32);
    ((hi << 32) | lo) as i64
}

fn push_items(out: &mut Vec<i32>, items: &[SortItemSpec]) {
    out.push(items.len() as i32);
    for it in items {
        out.push(it.pos);
        out.push(it.sortop as i32);
        out.push(it.collid as i32);
        out.push(it.nulls_first);
    }
}

fn read_items(ints: &[i32], at: &mut usize) -> Vec<SortItemSpec> {
    let n = ints[*at] as usize;
    *at += 1;
    let mut items = Vec::with_capacity(n);
    for _ in 0..n {
        items.push(SortItemSpec {
            pos: ints[*at],
            sortop: ints[*at + 1] as u32,
            collid: ints[*at + 2] as u32,
            nulls_first: ints[*at + 3],
        });
        *at += 4;
    }
    items
}

/// Pure-Rust encoder matching `sift_agg_derive_pack()`.
pub fn encode_derive_spec(spec: &DerivePackSpec) -> Vec<i32> {
    let mut out = Vec::with_capacity(64 + spec.derives.len() * 32);
    out.push(spec.derives.len() as i32);
    for d in &spec.derives {
        out.push(d.kind);
        out.push(d.src.attno);
        out.push(d.src.typid as i32);
        out.push(d.ncond);
        out.push(d.else_len);
        out.push(d.src.src);
        out.push(d.src.slot);
        out.push(d.src.scale);
        out.push(d.src.jleaf);
        out.push(d.src.jflags);
        out.push(d.utf8);
        push_i64(&mut out, d.aux);
        for c in 0..(d.ncond as usize) {
            let cc = d.cond[c];
            out.push(cc.attno);
            out.push(cc.typid as i32);
            out.push(cc.src);
            out.push(cc.slot);
            out.push(cc.jleaf);
            out.push(cc.jflags);
            push_i64(&mut out, d.cval[c]);
        }
        for &b in &d.else_bytes {
            out.push(i32::from(b));
        }
    }
    out.extend_from_slice(&spec.key_derives);
    out.extend_from_slice(&spec.agg_derives);
    out.extend_from_slice(&spec.fcol_derives);
    out.push(spec.affine);
    out.push(spec.aff_type as i32);
    push_i64(&mut out, spec.aff_lo);
    push_i64(&mut out, spec.aff_hi);
    out.push(spec.rows);
    out.push(spec.groups_est as i32);
    out.push(spec.topk as i32);
    out.push(spec.topk_ties);
    out.push(spec.rows_unbounded);
    push_items(&mut out, &spec.topk_items);
    out.push(spec.outs.len() as i32);
    for &(from, at_idx) in &spec.outs {
        out.push(from);
        out.push(at_idx);
    }
    out.push(spec.lock_k as i32);
    out.push(spec.having);
    push_items(&mut out, &spec.ord_items);
    out
}

/// Pure-Rust decoder matching `sift_agg_derive_unpack()`.
pub fn decode_derive_spec(ints: &[i32], start: usize, nkeys: usize, naggs: usize, nfcols: usize) -> DerivePackSpec {
    let mut at = start;
    let nderive = ints[at] as usize;
    at += 1;
    let mut derives = Vec::with_capacity(nderive);
    for _ in 0..nderive {
        let kind = ints[at];
        let src = DeriveCol {
            attno: ints[at + 1],
            typid: ints[at + 2] as u32,
            src: ints[at + 5],
            slot: ints[at + 6],
            scale: ints[at + 7],
            jleaf: ints[at + 8],
            jflags: ints[at + 9],
        };
        let ncond = ints[at + 3];
        let else_len = ints[at + 4];
        let utf8 = ints[at + 10];
        let aux = read_i64(ints, at + 11);
        at += 13;
        let mut cond = Vec::with_capacity(ncond as usize);
        let mut cval = Vec::with_capacity(ncond as usize);
        for _ in 0..(ncond as usize) {
            cond.push(DeriveCol {
                attno: ints[at],
                typid: ints[at + 1] as u32,
                src: ints[at + 2],
                slot: ints[at + 3],
                scale: 0,
                jleaf: ints[at + 4],
                jflags: ints[at + 5],
            });
            cval.push(read_i64(ints, at + 6));
            at += 8;
        }
        let mut else_bytes = [0u8; SIFT_AGG_ELSE_BYTES];
        for b in &mut else_bytes {
            *b = ints[at] as u8;
            at += 1;
        }
        derives.push(DeriveEntry { kind, src, ncond, else_len, utf8, aux, cond, cval, else_bytes });
    }
    let key_derives = ints[at..at + nkeys].to_vec();
    at += nkeys;
    let agg_derives = ints[at..at + naggs].to_vec();
    at += naggs;
    let fcol_derives = ints[at..at + nfcols].to_vec();
    at += nfcols;
    let affine = ints[at];
    let aff_type = ints[at + 1] as u32;
    let aff_lo = read_i64(ints, at + 2);
    let aff_hi = read_i64(ints, at + 4);
    let rows = ints[at + 6];
    let groups_est = ints[at + 7] as u32;
    let topk = ints[at + 8] as u32;
    let topk_ties = ints[at + 9];
    let rows_unbounded = ints[at + 10];
    at += 11;
    let topk_items = read_items(ints, &mut at);
    let nout = ints[at] as usize;
    at += 1;
    let mut outs = Vec::with_capacity(nout);
    for _ in 0..nout {
        outs.push((ints[at], ints[at + 1]));
        at += 2;
    }
    let lock_k = ints[at] as u32;
    let having = ints[at + 1];
    at += 2;
    let ord_items = read_items(ints, &mut at);
    DerivePackSpec {
        derives,
        key_derives,
        agg_derives,
        fcol_derives,
        affine,
        aff_type,
        aff_lo,
        aff_hi,
        rows,
        groups_est,
        topk,
        topk_ties,
        rows_unbounded,
        topk_items,
        outs,
        lock_k,
        having,
        ord_items,
    }
}

/// The limits and encoding that decide which expressions derive.
#[derive(Clone, Copy, Debug)]
pub struct DeriveEnv {
    pub arithmetic: bool,
    pub utf8: bool,
    /// UTF-8 or a single byte encoding.
    pub countable_characters: bool,
    pub max_case: usize,
    pub max_tokens: usize,
    pub max_stack: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct CaseHead<N> {
    pub has_arg: bool,
    pub whens: N,
    pub fallback: N,
}

/// What the derivations read from the expression and from the stored columns that `R` resolves.
pub trait DeriveHost<R: Copy>: ExprHost {
    type Column: Copy;

    fn environment(&self, resolver: R) -> Result<DeriveEnv, Self::Error>;
    /// The stored column that `e` reads.
    fn column(&self, resolver: R, e: Self::Node) -> Result<Option<Self::Column>, Self::Error>;
    fn describe(&self, column: &Self::Column) -> DeriveCol;
    /// The bytes of a constant, which is a text.
    fn text_bytes(&self, node: Self::Node) -> Result<Vec<u8>, Self::Error>;
    fn type_class(&self, typid: u32) -> Result<u32, Self::Error>;
    fn type_base(&self, typid: u32) -> Result<u32, Self::Error>;
    fn case_fields(&self, node: Self::Node) -> Result<Option<CaseHead<Self::Node>>, Self::Error>;
    /// The condition and the result of a `WHEN` arm.
    fn when_fields(&self, node: Self::Node) -> Result<(Self::Node, Self::Node), Self::Error>;
    /// The arguments of an `AND`.
    fn and_args(&self, node: Self::Node) -> Result<Option<Self::Node>, Self::Error>;
    /// The stride of a `date_trunc` unit.
    fn date_trunc_unit(&self, unit: Self::Node) -> Result<Option<i64>, Self::Error>;
    /// The source and the stride of a `date_trunc` call.
    fn date_trunc_source(&self, e: Self::Node) -> Result<Option<(Self::Node, i64)>, Self::Error>;
}

/// A group key that truncates a stored column to a stride.
#[derive(Clone, Copy, Debug)]
pub struct DateBin<C> {
    pub stride: i64,
    pub date_source: bool,
    pub column: C,
    /// The type that the column gives in the key.
    pub typid: u32,
}

/// The column under `date(date_trunc(unit, date_column::timestamp))`, for a unit below a day.
fn truncated_date<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    e: H::Node,
) -> Result<Option<DateBin<H::Column>>, H::Error> {
    if e.is_null() || tag(host, e)? != NT_FUNC {
        return Ok(None);
    }
    let outer = host.function_fields(e)?;
    let (trunc_fn, date_fn) = match outer.funcid {
        FN_DATE_TIMESTAMPTZ => (FN_DATE_TRUNC_TSTZ, FN_TIMESTAMPTZ_DATE),
        FN_DATE_TIMESTAMP => (FN_DATE_TRUNC_TS, FN_TIMESTAMP_DATE),
        _ => return Ok(None),
    };
    let &[trunc] = host.items(outer.args)?.as_slice() else {
        return Ok(None);
    };
    if tag(host, trunc)? != NT_FUNC {
        return Ok(None);
    }
    let trunc = host.function_fields(trunc)?;
    let &[unit, cast] = host.items(trunc.args)?.as_slice() else {
        return Ok(None);
    };
    if tag(host, unit)? != NT_CONST || tag(host, cast)? != NT_FUNC {
        return Ok(None);
    }
    let cast = host.function_fields(cast)?;
    let &[arg] = host.items(cast.args)?.as_slice() else {
        return Ok(None);
    };
    if trunc.funcid != trunc_fn || cast.funcid != date_fn {
        return Ok(None);
    }
    let Some(stride) = host.date_trunc_unit(unit)?.filter(|&us| !(us > 0 && us < SIFT_DATEBIN_DAY)) else {
        return Ok(None);
    };
    let column = host.column(resolver, arg)?.filter(|column| host.describe(column).typid == DATEOID);
    Ok(column.map(|column| DateBin { stride, date_source: true, column, typid: DATEOID }))
}

/// The stored column and stride of a `date_trunc` group key.
pub fn date_trunc_bin<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    e: H::Node,
) -> Result<Option<DateBin<H::Column>>, H::Error> {
    if let Some(bin) = truncated_date(host, resolver, e)? {
        return Ok(Some(bin));
    }
    let Some((source, stride)) = host.date_trunc_source(e)? else {
        return Ok(None);
    };
    let Some(column) = host.column(resolver, source)? else {
        return Ok(None);
    };
    let date_source = host.describe(&column).typid == DATEOID;
    Ok(Some(DateBin { stride, date_source, column, typid: host.expr_type(e)?.0 }))
}

struct ArithState {
    cols: Vec<DeriveCol>,
    tokens: Vec<u8>,
    const_bits: Option<i64>,
    depth: i32,
    max_tokens: usize,
    max_stack: i32,
    max_cols: usize,
}

impl ArithState {
    fn push_operator(&mut self, token: u8) -> bool {
        if self.tokens.len() >= self.max_tokens {
            return false;
        }
        self.tokens.push(token);
        true
    }

    fn push_operand(&mut self, token: u8) -> bool {
        self.depth += 1;
        self.depth <= self.max_stack && self.push_operator(token)
    }
}

fn stored<R: Copy, H: DeriveHost<R>>(host: &H, resolver: R, e: H::Node) -> Result<Option<DeriveCol>, H::Error> {
    Ok(host.column(resolver, e)?.map(|column| host.describe(&column)))
}

fn arith_col<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    a: &mut ArithState,
    e: H::Node,
) -> Result<bool, H::Error> {
    let Some(col) = stored(host, resolver, e)?.filter(|c| matches!(c.typid, FLOAT8OID | INT2OID | INT4OID | INT8OID))
    else {
        return Ok(false);
    };
    let at = match a.cols.iter().position(|c| *c == col) {
        Some(at) => at,
        None if a.cols.len() < a.max_cols => {
            a.cols.push(col);
            a.cols.len() - 1
        }
        None => return Ok(false),
    };
    Ok(a.push_operand(SIFT_ARITH_COL + at as u8))
}

fn arith_walk<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    a: &mut ArithState,
    e: H::Node,
) -> Result<bool, H::Error> {
    let node = tag(host, e)?;
    if node == NT_OP {
        let op = host.operator_fields(e)?;
        if let &[left, right] = host.items(op.args)?.as_slice() {
            let token = match host.operator_func(op.opno)? {
                FN_FLOAT8_PL => SIFT_ARITH_ADD,
                FN_FLOAT8_MI => SIFT_ARITH_SUB,
                FN_FLOAT8_MUL => SIFT_ARITH_MUL,
                _ => return Ok(false),
            };
            if !arith_walk(host, resolver, a, left)? || !arith_walk(host, resolver, a, right)? {
                return Ok(false);
            }
            a.depth -= 1;
            return Ok(a.push_operator(token));
        }
    }
    if node == NT_FUNC {
        let func = host.function_fields(e)?;
        if matches!(func.funcid, FN_FLOAT8_INT2 | FN_FLOAT8_INT4 | FN_FLOAT8_INT8)
            && let &[arg] = host.items(func.args)?.as_slice()
        {
            return arith_col(host, resolver, a, arg);
        }
    }
    if node == NT_CONST {
        let constant = host.const_fields(e)?;
        if !constant.is_null && constant.typid == FLOAT8OID && a.const_bits.is_none() {
            a.const_bits = Some(constant.datum as i64);
            return Ok(a.push_operand(SIFT_ARITH_CONST));
        }
    }
    if host.expr_type(e)?.0 == FLOAT8OID {
        return arith_col(host, resolver, a, e);
    }
    Ok(false)
}

/// The bytes of a text constant that is not NULL.
fn text_const<R: Copy, H: DeriveHost<R>>(host: &H, e: H::Node) -> Result<Option<Vec<u8>>, H::Error> {
    if e.is_null() || tag(host, e)? != NT_CONST {
        return Ok(None);
    }
    let constant = host.const_fields(e)?;
    if constant.is_null || host.type_class(constant.typid)? != SAGG_C_TEXT as u32 {
        return Ok(None);
    }
    Ok(Some(host.text_bytes(e)?))
}

fn text_column<R: Copy, H: DeriveHost<R>>(host: &H, resolver: R, e: H::Node) -> Result<Option<DeriveCol>, H::Error> {
    let Some(col) = stored(host, resolver, e)? else {
        return Ok(None);
    };
    Ok((host.type_class(col.typid)? == SAGG_C_TEXT as u32).then_some(col))
}

/// `regexp_replace` to the host of a URL, and `extract` of the minute or hour, as group keys.
fn key_function<R: Copy, H: DeriveHost<R>>(host: &H, resolver: R, e: H::Node) -> Result<Option<DeriveEntry>, H::Error> {
    let func = host.function_fields(e)?;
    match *host.items(func.args)?.as_slice() {
        [url, pattern, replacement] if func_named(host, func.funcid, "regexp_replace")? => {
            if text_const(host, pattern)?.as_deref() == Some(URL_HOST_PATTERN)
                && text_const(host, replacement)?.as_deref() == Some(b"\\1")
                && let Some(src) = text_column(host, resolver, url)?
            {
                return Ok(Some(DeriveEntry { kind: SVD_URL_HOST, src, ..DeriveEntry::default() }));
            }
        }
        [unit, time] if func_named(host, func.funcid, "extract")? => {
            if let Some(src) = stored(host, resolver, time)?.filter(|src| src.typid == TIMESTAMPOID) {
                let aux = match text_const(host, unit)?.as_deref() {
                    Some(b"minute") => 60_000_000,
                    Some(b"hour") => 3_600_000_000,
                    _ => return Ok(None),
                };
                return Ok(Some(DeriveEntry { kind: SVD_EXTRACT, src, aux, ..DeriveEntry::default() }));
            }
        }
        _ => {}
    }
    Ok(None)
}

/// The column and value of `column = constant` over `int2` and `int4`.
fn equality_case<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    q: H::Node,
) -> Result<Option<(DeriveCol, i64)>, H::Error> {
    if tag(host, q)? != NT_OP {
        return Ok(None);
    }
    let op = host.operator_fields(q)?;
    let &[column, value] = host.items(op.args)?.as_slice() else {
        return Ok(None);
    };
    if tag(host, value)? != NT_CONST {
        return Ok(None);
    }
    let constant = host.const_fields(value)?;
    let name = op_name(host, op.opno)?;
    if constant.is_null || !name.starts_with("int") || !name.ends_with("eq") {
        return Ok(None);
    }
    let Some(col) = stored(host, resolver, column)? else {
        return Ok(None);
    };
    if host.type_class(col.typid)? != SAGG_C_I32 as u32 {
        return Ok(None);
    }
    let value = match host.type_base(constant.typid)? {
        INT2OID => i64::from(constant.datum as i16),
        INT4OID => i64::from(constant.datum as i32),
        _ => constant.datum as i64,
    };
    Ok(Some((col, value)))
}

/// `CASE WHEN a = 1 AND b = 2 THEN text_column ELSE 'constant' END` as a group key.
fn key_case<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    e: H::Node,
    max_case: usize,
) -> Result<Option<DeriveEntry>, H::Error> {
    let Some(case) = host.case_fields(e)?.filter(|case| !case.has_arg && !case.fallback.is_null()) else {
        return Ok(None);
    };
    let &[when] = host.items(case.whens)?.as_slice() else {
        return Ok(None);
    };
    if tag(host, case.fallback)? != NT_CONST {
        return Ok(None);
    }
    let (condition, result) = host.when_fields(when)?;
    let Some(fallback) = text_const(host, case.fallback)?.filter(|text| text.len() <= SIFT_AGG_ELSE_BYTES) else {
        return Ok(None);
    };
    let Some(src) = text_column(host, resolver, result)? else {
        return Ok(None);
    };
    let conditions = match host.and_args(condition)? {
        Some(args) => host.items(args)?,
        None => vec![condition],
    };
    if conditions.is_empty() || conditions.len() > max_case {
        return Ok(None);
    }
    let mut d = DeriveEntry { kind: SVD_CASE_STR, src, else_len: fallback.len() as i32, ..DeriveEntry::default() };
    d.else_bytes[..fallback.len()].copy_from_slice(&fallback);
    for q in conditions {
        let Some((col, value)) = equality_case(host, resolver, q)? else {
            return Ok(None);
        };
        d.cond.push(col);
        d.cval.push(value);
    }
    d.ncond = d.cond.len() as i32;
    Ok(Some(d))
}

/// A `float8` expression over stored columns and at most one constant as a postfix program.
fn arithmetic<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    e: H::Node,
    env: DeriveEnv,
) -> Result<Option<DeriveEntry>, H::Error> {
    let mut state = ArithState {
        cols: Vec::new(),
        tokens: Vec::new(),
        const_bits: None,
        depth: 0,
        max_tokens: env.max_tokens,
        max_stack: env.max_stack,
        max_cols: env.max_case + 1,
    };
    if !arith_walk(host, resolver, &mut state, e)?
        || state.cols.is_empty()
        || state.depth != 1
        || state.tokens.len() > 8 * (state.cols.len() - 1)
    {
        return Ok(None);
    }
    let mut cval = vec![0i64; state.cols.len() - 1];
    for (i, &token) in state.tokens.iter().enumerate() {
        cval[i / 8] |= i64::from(token) << (8 * (i % 8));
    }
    Ok(Some(DeriveEntry {
        kind: SVD_ARITH,
        src: state.cols[0],
        ncond: cval.len() as i32,
        aux: state.const_bits.unwrap_or(0),
        cond: state.cols[1..].to_vec(),
        cval,
        ..DeriveEntry::default()
    }))
}

/// How an expression derives from stored columns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Derivation {
    /// The derivation and the type it gives.
    Entry(Box<DeriveEntry>, u32),
    /// No derivation of its own, but value numbering may evaluate it.
    Numbered(u32),
    None,
}

/// The derivation of `e`; a group `key` derives differently from an aggregate argument.
pub fn derive_of<R: Copy, H: DeriveHost<R>>(
    host: &H,
    resolver: R,
    e: H::Node,
    key: bool,
) -> Result<Derivation, H::Error> {
    let env = host.environment(resolver)?;
    let node = tag(host, e)?;
    let entry = |d: DeriveEntry, typid| Derivation::Entry(Box::new(d), typid);
    if key {
        let derived =
            if node == NT_FUNC { key_function(host, resolver, e)? } else { key_case(host, resolver, e, env.max_case)? };
        return Ok(match derived {
            Some(d) => entry(d, host.expr_type(e)?.0),
            None => Derivation::None,
        });
    }
    let typid = host.expr_type(e)?.0;
    if env.arithmetic
        && node == NT_OP
        && typid == FLOAT8OID
        && let Some(d) = arithmetic(host, resolver, e, env)?
    {
        return Ok(entry(d, typid));
    }
    if node == NT_FUNC && env.countable_characters {
        let func = host.function_fields(e)?;
        if let &[arg] = host.items(func.args)?.as_slice()
            && func_named(host, func.funcid, "length")?
            && let Some(src) = text_column(host, resolver, arg)?
        {
            let utf8 = i32::from(env.utf8);
            return Ok(entry(DeriveEntry { kind: SVD_STRLEN, src, utf8, ..DeriveEntry::default() }, typid));
        }
    }
    Ok(Derivation::Numbered(typid))
}
