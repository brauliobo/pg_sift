//! Safe-Rust derivation compilation (`date_trunc`, `SVD_URL_HOST`, `SVD_EXTRACT`,
//! `SVD_CASE_STR`, `SVD_ARITH`, `SVD_STRLEN`, `SVD_NUM_EXPR`) and `SiftAggSpec`
//! derivation packing/unpacking for `src/agg/plan/rewrite.c`.

use super::{
    BR_CATALOG, BR_NODE_META, BR_READ_NODE, DATEOID, FN_DATE_TIMESTAMP, FN_DATE_TIMESTAMPTZ,
    FN_DATE_TRUNC_TS, FN_DATE_TRUNC_TSTZ, FN_FLOAT8_INT2, FN_FLOAT8_INT4, FN_FLOAT8_INT8,
    FN_FLOAT8_MI, FN_FLOAT8_MUL, FN_FLOAT8_PL, FN_TIMESTAMP_DATE, FN_TIMESTAMPTZ_DATE, NT_CONST,
    NT_FUNC, NT_OP, PlanHost, PlanHostOps, TIMESTAMPOID,
    rewrite::{
        RW_DATE_TRUNC, RW_DERIVE_ENV, RW_DERIVE_WRITE, RW_RESOLVE_COL, RW_VN_DERIVE, SAGG_C_I32,
        SAGG_C_TEXT, SIFT_AGG_ELSE_BYTES, SIFT_ARITH_ADD, SIFT_ARITH_COL, SIFT_ARITH_CONST,
        SIFT_ARITH_MUL, SIFT_ARITH_SUB, SVD_ARITH, SVD_CASE_STR, SVD_EXTRACT, SVD_STRLEN,
        SVD_URL_HOST, func_named, op_func_name,
    },
};
use crate::runtime_layout::SIFT_DATEBIN_DAY;
use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, INT8OID};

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
pub fn decode_derive_spec(
    ints: &[i32],
    start: usize,
    nkeys: usize,
    naggs: usize,
    nfcols: usize,
) -> DerivePackSpec {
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
        derives.push(DeriveEntry {
            kind,
            src,
            ncond,
            else_len,
            utf8,
            aux,
            cond,
            cval,
            else_bytes,
        });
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

/// Top-level safe-Rust entry point for `sift_agg_date_trunc_bin`.
pub(crate) fn run_date_trunc_bin<H: PlanHost>(
    host: &H,
    rs: u64,
    e: u64,
) -> Result<Option<(i64, bool)>, H::Error> {
    if e != 0 && host.node_tag(e)? == NT_FUNC {
        let out_f = host.func_fields(e)?;
        let out_fn = out_f[1] as u32;
        if matches!(out_fn, FN_DATE_TIMESTAMPTZ | FN_DATE_TIMESTAMP) && host.len_of(out_f[0])? == 1
        {
            let tnode = host.nth_ptr(out_f[0], 0)?;
            if host.node_tag(tnode)? == NT_FUNC {
                let tf = host.func_fields(tnode)?;
                if host.len_of(tf[0])? == 2 {
                    let u_arg = host.nth_ptr(tf[0], 0)?;
                    let c_arg = host.nth_ptr(tf[0], 1)?;
                    if host.node_tag(u_arg)? == NT_CONST && host.node_tag(c_arg)? == NT_FUNC {
                        let cf = host.func_fields(c_arg)?;
                        let pair_ok = host.len_of(cf[0])? == 1
                            && ((out_fn == FN_DATE_TIMESTAMPTZ
                                && tf[1] as u32 == FN_DATE_TRUNC_TSTZ
                                && cf[1] as u32 == FN_TIMESTAMPTZ_DATE)
                                || (out_fn == FN_DATE_TIMESTAMP
                                    && tf[1] as u32 == FN_DATE_TRUNC_TS
                                    && cf[1] as u32 == FN_TIMESTAMP_DATE));
                        if pair_ok {
                            let ur = host.ext0(RW_DATE_TRUNC, u_arg, 0, 0)?;
                            let us = ur[1] as i64;
                            if ur[0] != 0 && !(us > 0 && us < SIFT_DATEBIN_DAY) {
                                let col_arg = host.nth_ptr(cf[0], 0)?;
                                let cr = host.ext0(RW_RESOLVE_COL, rs, col_arg, 1)?;
                                if cr[0] != 0 && (cr[1] as u32) == DATEOID {
                                    return Ok(Some((us, true)));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let sr = host.ext0(RW_DATE_TRUNC, e, 0, 1)?;
    if sr[0] == 0 {
        return Ok(None);
    }
    let stride = sr[1] as i64;
    let cr = host.ext0(RW_RESOLVE_COL, rs, sr[0], 1)?;
    if cr[0] == 0 {
        return Ok(None);
    }
    let date_src = (cr[1] as u32) == DATEOID;
    let etype = host.br0(BR_NODE_META, e, 0, 0)?[0] as u32;
    let _ = host.ext0(RW_RESOLVE_COL, u64::from(etype), 0, 2)?;
    Ok(Some((stride, date_src)))
}

struct ArithState {
    cols: Vec<DeriveCol>,
    tokens: Vec<u8>,
    has_const: bool,
    const_bits: i64,
    depth: i32,
    max_depth: i32,
    max_tokens: usize,
    max_stack: i32,
    max_cols: usize,
}

impl ArithState {
    fn push_tok(&mut self, tok: u8) -> bool {
        if self.tokens.len() >= self.max_tokens {
            return false;
        }
        self.tokens.push(tok);
        true
    }
}

fn resolve_derive_col<H: PlanHost>(
    host: &H,
    rs: u64,
    e: u64,
) -> Result<Option<DeriveCol>, H::Error> {
    let r = host.ext0(RW_RESOLVE_COL, rs, e, 0)?;
    if r[0] == 0 {
        return Ok(None);
    }
    Ok(Some(DeriveCol {
        attno: r[1] as i32,
        typid: (r[1] >> 32) as u32,
        src: r[2] as i32,
        slot: (r[2] >> 32) as i32,
        scale: r[3] as i16 as i32,
        jleaf: ((r[3] >> 16) as i16) as i32,
        jflags: (r[3] >> 32) as i32,
    }))
}

fn arith_col<H: PlanHost>(host: &H, rs: u64, a: &mut ArithState, e: u64) -> Result<bool, H::Error> {
    let Some(col) = resolve_derive_col(host, rs, e)? else {
        return Ok(false);
    };
    if !matches!(col.typid, FLOAT8OID | INT2OID | INT4OID | INT8OID) {
        return Ok(false);
    }
    let at = if let Some(pos) = a.cols.iter().position(|c| *c == col) {
        pos
    } else {
        if a.cols.len() >= a.max_cols {
            return Ok(false);
        }
        a.cols.push(col);
        a.cols.len() - 1
    };
    a.depth += 1;
    if a.depth > a.max_stack || !a.push_tok(SIFT_ARITH_COL + at as u8) {
        return Ok(false);
    }
    a.max_depth = a.max_depth.max(a.depth);
    Ok(a.max_depth > 0)
}

fn arith_walk<H: PlanHost>(
    host: &H,
    rs: u64,
    a: &mut ArithState,
    e: u64,
) -> Result<bool, H::Error> {
    let tag = host.node_tag(e)?;
    if tag == NT_OP {
        let op = host.op_fields(e)?;
        if host.len_of(op[0])? == 2 {
            let fnoid = host.br0(BR_CATALOG, op[1], 1, 0)?[0] as u32;
            let tok = match fnoid {
                FN_FLOAT8_PL => SIFT_ARITH_ADD,
                FN_FLOAT8_MI => SIFT_ARITH_SUB,
                FN_FLOAT8_MUL => SIFT_ARITH_MUL,
                _ => return Ok(false),
            };
            if !arith_walk(host, rs, a, host.nth_ptr(op[0], 0)?)?
                || !arith_walk(host, rs, a, host.nth_ptr(op[0], 1)?)?
            {
                return Ok(false);
            }
            a.depth -= 1;
            return Ok(a.push_tok(tok));
        }
    }
    if tag == NT_FUNC {
        let f = host.func_fields(e)?;
        if host.len_of(f[0])? == 1
            && matches!(
                f[1] as u32,
                FN_FLOAT8_INT2 | FN_FLOAT8_INT4 | FN_FLOAT8_INT8
            )
        {
            return arith_col(host, rs, a, host.nth_ptr(f[0], 0)?);
        }
    }
    if tag == NT_CONST {
        let c = host.const_head(e)?;
        if !c.is_null && c.typid == FLOAT8OID && !a.has_const {
            a.has_const = true;
            a.const_bits = c.datum as i64;
            a.depth += 1;
            if a.depth > a.max_stack || !a.push_tok(SIFT_ARITH_CONST) {
                return Ok(false);
            }
            a.max_depth = a.max_depth.max(a.depth);
            return Ok(a.max_depth > 0);
        }
    }
    if host.br0(BR_NODE_META, e, 0, 0)?[0] as u32 == FLOAT8OID {
        return arith_col(host, rs, a, e);
    }
    Ok(false)
}

fn read_text_const<H: PlanHost>(
    host: &H,
    e: u64,
    buf: &mut [u8],
) -> Result<Option<usize>, H::Error> {
    if e == 0 || host.node_tag(e)? != NT_CONST {
        return Ok(None);
    }
    let c = host.const_head(e)?;
    if c.is_null || host.br0(BR_CATALOG, u64::from(c.typid), 6, 0)?[2] != u64::from(SAGG_C_TEXT) {
        return Ok(None);
    }
    let r = host.br(BR_READ_NODE, e, 6, 0, &[], &[], buf)?;
    if r[0] == 0 {
        return Ok(None);
    }
    Ok(Some(r[1] as usize))
}

fn write_derive<H: PlanHost>(host: &H, d: &DeriveEntry) -> Result<(), H::Error> {
    let mut u64s = Vec::with_capacity(8 + d.cond.len() * 4);
    u64s.push(d.kind as u64);
    u64s.push(d.src.attno as u32 as u64 | (u64::from(d.src.typid) << 32));
    u64s.push(d.src.src as u32 as u64 | ((d.src.slot as u32 as u64) << 32));
    u64s.push(
        (d.src.scale as i16 as u16 as u64)
            | ((d.src.jleaf as i16 as u16 as u64) << 16)
            | ((d.src.jflags as u32 as u64) << 32),
    );
    u64s.push(d.ncond as u32 as u64 | ((d.else_len as u32 as u64) << 32));
    u64s.push(d.utf8 as u64);
    u64s.push(d.aux as u64);
    for (i, cc) in d.cond.iter().enumerate() {
        u64s.push(cc.attno as u32 as u64 | (u64::from(cc.typid) << 32));
        u64s.push(cc.src as u32 as u64 | ((cc.slot as u32 as u64) << 32));
        u64s.push((cc.jleaf as i16 as u16 as u64) | ((cc.jflags as u32 as u64) << 32));
        u64s.push(d.cval.get(i).copied().unwrap_or(0) as u64);
    }
    let mut eb = d.else_bytes;
    let _ = host.ext(
        RW_DERIVE_WRITE,
        0,
        0,
        d.cond.len() as i32,
        &u64s,
        &[],
        &mut eb,
    )?;
    Ok(())
}

/// Top-level safe-Rust entry point for `sift_agg_derive_of`.
pub fn run_derive_of<H: PlanHost>(
    host: &H,
    rs: u64,
    e: u64,
    key: bool,
) -> Result<Option<u32>, H::Error> {
    let env = host.ext0(RW_DERIVE_ENV, rs, 0, 0)?;
    let (arith_ok, is_utf8, utf8_or_1b) = ((env[0] & 1) != 0, (env[0] & 2) != 0, (env[0] & 4) != 0);
    let (max_case, max_tokens, max_stack) = (env[1] as usize, env[2] as usize, env[3] as i32);
    let tag = host.node_tag(e)?;
    let mut d = DeriveEntry::default();

    if key && tag == NT_FUNC {
        let f = host.func_fields(e)?;
        let fnoid = f[1] as u32;
        let nargs = host.len_of(f[0])?;
        let mut tbuf = [0u8; 64];
        if nargs == 3
            && func_named(host, fnoid, "regexp_replace")?
            && let Some(l1) = read_text_const(host, host.nth_ptr(f[0], 1)?, &mut tbuf)?
            && core::str::from_utf8(&tbuf[..l1.min(tbuf.len())]).ok()
                == Some("^https?://(?:www\\.)?([^/]+)/.*$")
            && let Some(l2) = read_text_const(host, host.nth_ptr(f[0], 2)?, &mut tbuf)?
            && core::str::from_utf8(&tbuf[..l2.min(tbuf.len())]).ok() == Some("\\1")
            && let Some(src) = resolve_derive_col(host, rs, host.nth_ptr(f[0], 0)?)?
            && host.br0(BR_CATALOG, u64::from(src.typid), 6, 0)?[2] == u64::from(SAGG_C_TEXT)
        {
            d.kind = SVD_URL_HOST;
            d.src = src;
            write_derive(host, &d)?;
            return Ok(Some(host.br0(BR_NODE_META, e, 0, 0)?[0] as u32));
        }
        if nargs == 2
            && func_named(host, fnoid, "extract")?
            && let Some(src) = resolve_derive_col(host, rs, host.nth_ptr(f[0], 1)?)?
            && src.typid == TIMESTAMPOID
            && let Some(l) = read_text_const(host, host.nth_ptr(f[0], 0)?, &mut tbuf)?
        {
            let aux = match core::str::from_utf8(&tbuf[..l.min(tbuf.len())]).unwrap_or("") {
                "minute" => 60_000_000i64,
                "hour" => 3_600_000_000i64,
                _ => 0,
            };
            if aux != 0 {
                d.kind = SVD_EXTRACT;
                d.src = src;
                d.aux = aux;
                write_derive(host, &d)?;
                return Ok(Some(host.br0(BR_NODE_META, e, 0, 0)?[0] as u32));
            }
        }
        return Ok(None);
    }

    if key {
        let ci = host.br0(BR_READ_NODE, e, 1, 0)?;
        if ci[0] != 0
            && ci[1] == 0
            && host.len_of(ci[2])? == 1
            && ci[3] != 0
            && host.node_tag(ci[3])? == NT_CONST
        {
            let wf = host.br0(BR_READ_NODE, host.nth_ptr(ci[2], 0)?, 2, 0)?;
            let mut ebuf = [0u8; 32];
            if let Some(elen) = read_text_const(host, ci[3], &mut ebuf)?
                && elen <= SIFT_AGG_ELSE_BYTES
                && let Some(src) = resolve_derive_col(host, rs, wf[1])?
                && host.br0(BR_CATALOG, u64::from(src.typid), 6, 0)?[2] == u64::from(SAGG_C_TEXT)
            {
                d.kind = SVD_CASE_STR;
                d.src = src;
                d.else_len = elen as i32;
                d.else_bytes[..elen].copy_from_slice(&ebuf[..elen]);
                let bx = host.br0(BR_READ_NODE, wf[0], 7, 0)?;
                let (is_and, cond_list) = (bx[0] == 0 && bx[1] != 0, bx[1]);
                let nconds = if is_and { host.len_of(cond_list)? } else { 1 };
                let mut ok = nconds > 0 && nconds <= max_case;
                for i in 0..nconds {
                    if !ok {
                        break;
                    }
                    let q = if is_and {
                        host.nth_ptr(cond_list, i)?
                    } else {
                        wf[0]
                    };
                    if host.node_tag(q)? != NT_OP {
                        ok = false;
                        break;
                    }
                    let op = host.op_fields(q)?;
                    if host.len_of(op[0])? != 2 {
                        ok = false;
                        break;
                    }
                    let rhs = host.nth_ptr(op[0], 1)?;
                    if host.node_tag(rhs)? != NT_CONST {
                        ok = false;
                        break;
                    }
                    let kh = host.const_head(rhs)?;
                    let mut fbuf = [0u8; 64];
                    let flen = op_func_name(host, op[1] as u32, &mut fbuf)?;
                    let fname = core::str::from_utf8(&fbuf[1..1 + flen]).unwrap_or("");
                    if kh.is_null
                        || fname.len() < 4
                        || !fname.starts_with("int")
                        || !fname.ends_with("eq")
                    {
                        ok = false;
                        break;
                    }
                    let Some(cc) = resolve_derive_col(host, rs, host.nth_ptr(op[0], 0)?)? else {
                        ok = false;
                        break;
                    };
                    if host.br0(BR_CATALOG, u64::from(cc.typid), 6, 0)?[2] != u64::from(SAGG_C_I32)
                    {
                        ok = false;
                        break;
                    }
                    let bt = host.br0(BR_CATALOG, u64::from(kh.typid), 3, 0)?[0] as u32;
                    let cv = match bt {
                        INT2OID => i64::from(kh.datum as i16),
                        INT4OID => i64::from(kh.datum as i32),
                        _ => kh.datum as i64,
                    };
                    d.cond.push(cc);
                    d.cval.push(cv);
                }
                if ok && !d.cond.is_empty() {
                    d.ncond = d.cond.len() as i32;
                    write_derive(host, &d)?;
                    return Ok(Some(host.br0(BR_NODE_META, e, 0, 0)?[0] as u32));
                }
            }
        }
        return Ok(None);
    }

    let etype = host.br0(BR_NODE_META, e, 0, 0)?[0] as u32;
    if arith_ok && tag == NT_OP && etype == FLOAT8OID {
        let mut st = ArithState {
            cols: Vec::new(),
            tokens: Vec::new(),
            has_const: false,
            const_bits: 0,
            depth: 0,
            max_depth: 0,
            max_tokens,
            max_stack,
            max_cols: max_case + 1,
        };
        if arith_walk(host, rs, &mut st, e)?
            && !st.cols.is_empty()
            && st.depth == 1
            && st.tokens.len() <= 8 * (st.cols.len() - 1)
        {
            let ncond = st.cols.len() - 1;
            let mut cval = vec![0i64; ncond];
            for (idx, &tok) in st.tokens.iter().enumerate() {
                cval[idx / 8] |= i64::from(tok) << (8 * (idx % 8));
            }
            d.kind = SVD_ARITH;
            d.src = st.cols[0];
            d.ncond = ncond as i32;
            d.aux = st.const_bits;
            d.cond = st.cols[1..].to_vec();
            d.cval = cval;
            write_derive(host, &d)?;
            return Ok(Some(etype));
        }
    }
    if tag == NT_FUNC && utf8_or_1b {
        let f = host.func_fields(e)?;
        if host.len_of(f[0])? == 1
            && func_named(host, f[1] as u32, "length")?
            && let Some(src) = resolve_derive_col(host, rs, host.nth_ptr(f[0], 0)?)?
            && host.br0(BR_CATALOG, u64::from(src.typid), 6, 0)?[2] == u64::from(SAGG_C_TEXT)
        {
            d.kind = SVD_STRLEN;
            d.src = src;
            d.utf8 = i32::from(is_utf8);
            write_derive(host, &d)?;
            return Ok(Some(etype));
        }
    }
    if host.ext0(RW_VN_DERIVE, rs, e, 0)?[0] != 0 {
        return Ok(Some(etype));
    }
    Ok(None)
}
