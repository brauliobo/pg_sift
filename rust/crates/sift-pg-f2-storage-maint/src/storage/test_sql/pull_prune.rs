use crate::f2::storage::abi::base::{CColDef, CColPred, CColValue};
use crate::f2::storage::abi::granule_gp::CSiftVec;
use crate::f2::storage::part::pull_prune::abi::CSiftF2PullSpec;
use crate::f2::storage::test_sql::format_vis_zone::CF2tColSchema;
use crate::f2::storage::test_sql::host::{
    LOCK_ACCESS_SHARE, REL_CLOSE_INDEX, REL_OPEN_PG_INDEX, RelGuard, SqlRet, arg_array_copy,
    arg_bool, arg_i32, arg_oid, arg_string, arg_text_array, d_i64, datum_record, datum_text,
    err_msg, pg_xact_ctx,
};
use crate::f2::storage::test_sql::requests;
use crate::host::{
    CSiftF2ElemStream, CSiftF2ExtBatch, CSiftF2PullCol, CSiftF2PullGroup, CSiftUnnestIn,
    sift_f2_pull_stats, sift_unnest_any, sift_unnest_count_codes, sift_unnest_done,
    sift_unnest_elem_mask, sift_unnest_expand, sift_unnest_semi, sift_unnest_weights,
};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_planner::unnest_exec::CSiftUnnestCursor;
const TP_MAX: usize = 8;
use sift_abi::agg::SIFT_VEC_LEN as VEC_LEN;
const VEC_WORDS: usize = VEC_LEN / 64;
use crate::f2::consts::COL_CMP_EQ;
const COL_CMP_NE: i32 = 2;
const COL_CMP_LT: i32 = 3;
use crate::f2::consts::COL_CMP_LE;
const COL_CMP_GT: i32 = 5;
use crate::f2::consts::COL_CMP_GE;
const COLK_SCALAR: u8 = 1;
const COLK_GROUP: u8 = 2;
const COLS_INT: u8 = 1;
const COLS_STR: u8 = 4;
const COLT_BOOL: u8 = 1;
use sift_abi::agg::{SVEC_BOOL, SVEC_DICT32, SVEC_F64, SVEC_I64};
#[repr(C)]
#[derive(Copy, Clone)]
struct CF2tPullStats {
    partitions_skipped: i64,
    parts_skipped: i64,
    granules_key_skipped: i64,
    _granules_router_skipped: i64,
    _cache: [u64; 8],
    granules_zone_skipped: i64,
    _granules_dict_skipped: i64,
    _granules_bloom_skipped: i64,
    _granules_skip_skipped: i64,
    granules_elem_skipped: i64,
    _granules_elem_dict_skipped: i64,
    granules_elem_elided: i64,
    granules_read: i64,
    child_chunks: i64,
    _child_streams_skipped: i64,
    child_dict_granules: i64,
    _child_dict_sparse: i64,
    child_str_granules: i64,
    _dirty_rows: i64,
    _aio_batches: i64,
    _aio_blocks: i64,
}
use crate::f2::storage::test_sql::enc::CStrViewRaw;
#[derive(Copy, Clone, Default)]
struct TestPred {
    slot: usize,
    op: i32,
    val: i64,
}
#[derive(Clone)]
struct GroupCell {
    k0: Option<String>,
    k1: Option<String>,
    n: i64,
}
struct PullTest {
    spec: CSiftF2PullSpec,
    col_buf: [CSiftF2PullCol; 16],
    grp_buf: [CSiftF2PullGroup; 1],
    rpred: [CColPred; TP_MAX],
    epred: [CColPred; TP_MAX],
    vals: [CColValue; 2 * TP_MAX],
    rt: [TestPred; TP_MAX],
    et: [TestPred; TP_MAX],
    nrt: usize,
    net: usize,
    first_int_child: Option<usize>,
    ncodes: usize,
    code_child: [usize; 2],
    out: [i64; 4],
    fallback: i64,
    groups: Vec<GroupCell>,
    emask: Vec<u64>,
    hits: Vec<u64>,
}
fn parse_op(s: &str) -> Result<i32, SiftError> {
    match s {
        "eq" => Ok(COL_CMP_EQ),
        "ne" => Ok(COL_CMP_NE),
        "lt" => Ok(COL_CMP_LT),
        "le" => Ok(COL_CMP_LE),
        "gt" => Ok(COL_CMP_GT),
        "ge" => Ok(COL_CMP_GE),
        _ => Err(err_msg(format!("unknown operator \"{s}\""))),
    }
}
#[inline]
fn holds(op: i32, v: i64, c: i64) -> bool {
    match op {
        COL_CMP_EQ => v == c,
        COL_CMP_NE => v != c,
        COL_CMP_LT => v < c,
        COL_CMP_LE => v <= c,
        COL_CMP_GT => v > c,
        _ => v >= c,
    }
}
#[inline]
fn bit_at(m: *const u64, i: u32) -> bool {
    if m.is_null() {
        return true;
    }
    let idx = (i >> 6) as usize;
    let words = unsafe { sift_pg_base::guard::opt_slice(m, idx + 1) };
    ((words[idx] >> (i & 63)) & 1) != 0
}
fn count_bits(words: &[u64], n: u32) -> i64 {
    let full = (n / 64) as usize;
    let mut total: i64 = words[..full]
        .iter()
        .map(|w| i64::from(w.count_ones()))
        .sum();
    let rem = n & 63;
    if rem != 0 {
        total += i64::from((words[full] & ((1u64 << rem) - 1)).count_ones());
    }
    total
}
fn parse_pred(txt: &str) -> Result<(usize, i32, i64), SiftError> {
    let mut it = txt.splitn(3, ':');
    let (Some(a), Some(b), Some(c)) = (it.next(), it.next(), it.next()) else {
        return Err(err_msg("a predicate is n:op:value"));
    };
    let n = a.trim().parse::<i32>().unwrap_or(0) as usize;
    let op = parse_op(b)?;
    let val = c.trim().parse::<i64>().unwrap_or(0);
    Ok((n, op, val))
}
fn vec_type_of(d: &CColDef) -> u32 {
    if d.store == COLS_STR {
        SVEC_DICT32
    } else if d.store == COLS_INT {
        SVEC_I64
    } else {
        SVEC_F64
    }
}
impl PullTest {
    fn new() -> Self {
        Self {
            spec: sift_pg_base::zero::FromZeros::new_zeroed(),
            col_buf: sift_pg_base::zero::FromZeros::new_zeroed(),
            grp_buf: sift_pg_base::zero::FromZeros::new_zeroed(),
            rpred: sift_pg_base::zero::FromZeros::new_zeroed(),
            epred: sift_pg_base::zero::FromZeros::new_zeroed(),
            vals: sift_pg_base::zero::FromZeros::new_zeroed(),
            rt: [TestPred::default(); TP_MAX],
            et: [TestPred::default(); TP_MAX],
            nrt: 0,
            net: 0,
            first_int_child: None,
            ncodes: 0,
            code_child: [0; 2],
            out: [0; 4],
            fallback: 0,
            groups: Vec::new(),
            emask: Vec::new(),
            hits: Vec::new(),
        }
    }
    fn add_col(&mut self, cols: &[CColDef], first: &[c_int], att: usize) -> usize {
        let leaf = first[att];
        let nc = self.spec.ncols as usize;
        for i in 0..nc {
            if self.col_buf[i].leaf == leaf {
                return i;
            }
        }
        self.col_buf[nc].leaf = leaf;
        self.col_buf[nc].vec_type = if cols[leaf as usize].r#type == COLT_BOOL {
            SVEC_BOOL
        } else {
            SVEC_I64
        };
        self.spec.ncols += 1;
        nc
    }
    fn setup(
        &mut self,
        schema: &CF2tColSchema,
        first: *const c_int,
        nleaves: *const c_int,
        preds: &[String],
        group_att: i32,
        children: &[i32],
        epreds: &[String],
        hint: bool,
    ) -> Result<(), SiftError> {
        let ncols = schema.ncols.max(0) as usize;
        let cols = unsafe { sift_pg_base::guard::opt_slice(schema.cols, ncols) };
        let natts = (group_att.max(0) as usize + 1).max(ncols + 1);
        let first_s = unsafe { sift_pg_base::guard::opt_slice(first, natts) };
        let nleaves_s = unsafe { sift_pg_base::guard::opt_slice(nleaves, natts) };
        let mut nv = 0usize;
        for txt in preds {
            let (att, op, val) = parse_pred(txt)?;
            let slot = self.add_col(cols, first_s, att);
            let leaf = first_s[att];
            self.rt[self.nrt] = TestPred { slot, op, val };
            self.vals[nv].v_bits = val as u64;
            self.rpred[self.nrt].col = leaf;
            self.rpred[self.nrt].op = op;
            self.rpred[self.nrt].nvals = 1;
            self.rpred[self.nrt].vals = (&raw const self.vals[nv]);
            nv += 1;
            self.nrt += 1;
        }
        if group_att > 0 {
            let ga = group_att as usize;
            let (f0, nl0) = (first_s[ga] as usize, nleaves_s[ga] as usize);
            let group = (f0..f0 + nl0)
                .find(|&i| cols[i].kind == COLK_GROUP)
                .ok_or_else(|| {
                    err_msg(format!("attribute {group_att} of the index is no array"))
                })?;
            self.spec.ngroups = 1;
            self.grp_buf[0].leaf = group as c_int;
            for (c, &ord) in children.iter().enumerate() {
                let mut k = 0i32;
                let mut found = None;
                for i in f0..f0 + nl0 {
                    if i32::from(cols[i].parent) == group as i32
                        && cols[i].kind == COLK_SCALAR
                        && cols[i].lane == 0
                    {
                        if k == ord {
                            found = Some(i);
                            break;
                        }
                        k += 1;
                    }
                }
                let leaf = found.ok_or_else(|| {
                    err_msg(format!(
                        "child {ord} of attribute {group_att} of the index does not exist"
                    ))
                })?;
                let vt = vec_type_of(&cols[leaf]);
                let ci = self.grp_buf[0].nchild as usize;
                self.grp_buf[0].child[ci].leaf = leaf as c_int;
                self.grp_buf[0].child[ci].vec_type = vt;
                self.grp_buf[0].nchild += 1;
                if self.first_int_child.is_none() && vt == SVEC_I64 {
                    self.first_int_child = Some(c);
                }
                if vt == SVEC_DICT32 && self.ncodes < 2 {
                    self.code_child[self.ncodes] = c;
                    self.ncodes += 1;
                }
            }
            for txt in epreds {
                let (child, op, val) = parse_pred(txt)?;
                self.et[self.net] = TestPred {
                    slot: child,
                    op,
                    val,
                };
                self.vals[nv].v_bits = val as u64;
                self.epred[self.net].col = self.grp_buf[0].child[child].leaf;
                self.epred[self.net].op = op;
                self.epred[self.net].nvals = 1;
                self.epred[self.net].vals = (&raw const self.vals[nv]);
                nv += 1;
                self.net += 1;
            }
        }
        self.spec.col = self.col_buf.as_mut_ptr();
        self.spec.group = self.grp_buf.as_mut_ptr();
        if hint {
            self.spec.npred = self.nrt as c_int;
            self.spec.pred = self.rpred.as_ptr();
            self.spec.nelem_pred = self.net as c_int;
            self.spec.elem_pred = self.epred.as_ptr();
        }
        Ok(())
    }
    fn grow(&mut self, n_elems: u32) {
        let words = (n_elems as usize) / 64 + 2;
        if words > self.emask.len() {
            self.emask.resize(words, 0);
            self.hits.resize(words, 0);
        }
    }
    fn add_group(
        &mut self,
        k0: Option<String>,
        k1: Option<String>,
        n: i64,
    ) -> Result<(), SiftError> {
        for g in &mut self.groups {
            if g.k0 == k0 && g.k1 == k1 {
                g.n += n;
                return Ok(());
            }
        }
        if self.groups.len() >= 512 {
            return Err(err_msg("the test holds 512 groups at most"));
        }
        self.groups.push(GroupCell { k0, k1, n });
        Ok(())
    }
    fn parent_mask(&self, b: &CSiftF2ExtBatch) -> [u64; VEC_WORDS] {
        let mut mask = [0u64; VEC_WORDS];
        let bcols = unsafe {
            sift_pg_base::guard::opt_slice(
                b.col.cast::<CSiftVec>(),
                self.spec.ncols.max(0) as usize,
            )
        };
        for i in 0..u32::from(b.n) {
            let mut ok = bit_at(b.live, i);
            let mut k = 0;
            while ok && k < self.nrt {
                let v = &bcols[self.rt[k].slot];
                ok = (v.all_valid || bit_at(v.valid, i))
                    && holds(self.rt[k].op, spec_value(v, i), self.rt[k].val);
                k += 1;
            }
            mask[(i >> 6) as usize] |= u64::from(ok) << (i & 63);
        }
        mask
    }
    fn first_col(&self, b: &CSiftF2ExtBatch, i: u32) -> i64 {
        if self.nrt == 0 {
            return 0;
        }
        let bcols = unsafe {
            sift_pg_base::guard::opt_slice(
                b.col.cast::<CSiftVec>(),
                self.spec.ncols.max(0) as usize,
            )
        };
        let v = &bcols[self.rt[0].slot];
        if v.all_valid || bit_at(v.valid, i) {
            spec_value(v, i)
        } else {
            0
        }
    }
    fn element_hits(&mut self, es: &CSiftF2ElemStream, lo: u32, hi: u32) {
        let w0 = (lo >> 6) as usize;
        let w1 = ((hi - 1) >> 6) as usize;
        for w in w0..=w1 {
            self.hits[w] = 0;
        }
        for e in lo..hi {
            let mut ok = true;
            let mut k = 0;
            while ok && k < self.net {
                let (valid, v) = child_int(es, self.et[k].slot, e);
                ok = valid && holds(self.et[k].op, v, self.et[k].val);
                k += 1;
            }
            self.hits[(e >> 6) as usize] |= u64::from(ok) << (e & 63);
        }
    }
    fn count_groups(&mut self, es: &CSiftF2ElemStream, lo: u32, hi: u32) -> Result<(), SiftError> {
        let c0 = self.code_child[0];
        let c1 = (self.ncodes > 1).then_some(self.code_child[1]);
        let coded =
            es.child_type[c0] == SVEC_DICT32 && c1.is_none_or(|c| es.child_type[c] == SVEC_DICT32);
        if coded {
            let d0 = unsafe { &*es.child_dict[c0] };
            let d1 = c1.map(|c| unsafe { &*es.child_dict[c] });
            let stride = d1.map_or(1, |d| d.n as usize + 1);
            let mut cells = vec![0u64; (d0.n as usize + 1) * stride];
            unsafe {
                sift_unnest_count_codes(
                    es.child_data[c0].cast::<u32>(),
                    es.child_valid[c0],
                    c1.map_or(ptr::null(), |c| es.child_data[c].cast::<u32>()),
                    c1.map_or(ptr::null(), |c| es.child_valid[c]),
                    d1.map_or(0, |d| d.n),
                    self.emask.as_ptr(),
                    lo,
                    hi,
                    cells.as_mut_ptr(),
                );
            }
            for s0 in 0..=d0.n as usize {
                for s1 in 0..stride {
                    let cnt = cells[s0 * stride + s1];
                    if cnt != 0 {
                        let k0 = (s0 > 0).then(|| dict_str(d0, (s0 - 1) as u32));
                        let k1 = d1.and_then(|d| (s1 > 0).then(|| dict_str(d, (s1 - 1) as u32)));
                        self.add_group(k0, k1, cnt as i64)?;
                    }
                }
            }
            return Ok(());
        }
        for e in lo..hi {
            if bit_at(self.emask.as_ptr(), e) {
                let k0 = view_str(es, c0, e);
                let k1 = c1.and_then(|c| view_str(es, c, e));
                self.add_group(k0, k1, 1)?;
            }
        }
        Ok(())
    }
    fn run_group_batch(
        &mut self,
        mode: &str,
        b: &CSiftF2ExtBatch,
        mask: &[u64; VEC_WORDS],
    ) -> Result<(), SiftError> {
        let es = unsafe { &*b.elem.cast::<CSiftF2ElemStream>() };
        let bn = u32::from(b.n);
        let words = ((bn + 63) / 64) as usize;
        let poison_s = unsafe { sift_pg_base::guard::opt_slice(es.poison, words) };
        let mut fallback = [0u64; VEC_WORDS];
        for w in 0..words {
            fallback[w] = if es.layout.n_parents < bn {
                mask[w]
            } else {
                mask[w] & poison_s[w]
            };
        }
        self.fallback += count_bits(&fallback, bn);
        if es.layout.n_parents < bn {
            return Ok(());
        }
        let mut uin = CSiftUnnestIn {
            lay: &raw const es.layout,
            parent_mask: mask.as_ptr(),
            elem_mask: ptr::null(),
            poison: es.poison,
            doc_valid: es.doc_valid,
            left: false,
        };
        if mode.starts_with("weights") {
            uin.left = mode == "weights_left";
            let mut weight = [0u32; VEC_LEN];
            let mut answered = [0u64; VEC_WORDS];
            self.out[0] +=
                unsafe { sift_unnest_weights(&uin, weight.as_mut_ptr(), answered.as_mut_ptr()) }
                    as i64;
            check_weights(&uin, &weight, bn)?;
            check_fallback(&fallback, &answered, bn)?;
            self.out[1] += count_bits(mask, bn) - count_bits(&fallback, bn);
            for i in 0..bn {
                self.out[3] += i64::from(weight[i as usize]) * self.first_col(b, i);
            }
            return Ok(());
        }
        self.grow(es.n_elems);
        let offsets = unsafe { sift_pg_base::guard::opt_slice(es.layout.offsets, bn as usize + 1) };
        let (off0, offn) = (offsets[0], offsets[bn as usize]);
        if mode == "semi" || mode == "any" {
            if offn > off0 {
                self.element_hits(es, off0, offn);
            }
            uin.elem_mask = self.hits.as_ptr();
            let mut hit = [0u64; VEC_WORDS];
            if mode == "any" {
                let mut known = [0u64; VEC_WORDS];
                unsafe {
                    sift_unnest_any(
                        &raw const es.layout,
                        self.hits.as_ptr(),
                        mask.as_ptr(),
                        es.doc_valid,
                        hit.as_mut_ptr(),
                        known.as_mut_ptr(),
                    );
                }
                for w in 0..words {
                    hit[w] &= !fallback[w];
                    known[w] &= !fallback[w];
                }
                self.out[0] += count_bits(&hit, bn);
                self.out[1] += count_bits(&known, bn);
                return Ok(());
            }
            let mut answered = [0u64; VEC_WORDS];
            self.out[0] += i64::from(unsafe {
                sift_unnest_semi(&uin, hit.as_mut_ptr(), answered.as_mut_ptr())
            });
            check_fallback(&fallback, &answered, bn)?;
            self.out[1] += count_bits(mask, bn) - count_bits(&fallback, bn);
            return Ok(());
        }
        let mut lo = off0;
        let mut hi = offn;
        if hi <= lo {
            return Ok(());
        }
        self.element_hits(es, lo, hi);
        uin.elem_mask = self.hits.as_ptr();
        self.out[0] += i64::from(unsafe {
            sift_unnest_elem_mask(&uin, self.emask.as_mut_ptr(), &mut lo, &mut hi)
        });
        if mode == "codes" {
            self.count_groups(es, lo, hi)?;
        }
        if mode == "elems"
            && let Some(fic) = self.first_int_child
        {
            for e in lo..hi {
                if bit_at(self.emask.as_ptr(), e) {
                    let (valid, v) = child_int(es, fic, e);
                    if valid {
                        self.out[1] += v;
                    }
                }
            }
        }
        Ok(())
    }
    fn run_batch(&mut self, mode: &str, b: &CSiftF2ExtBatch) -> Result<(), SiftError> {
        let mask = self.parent_mask(b);
        if mode != "rows" {
            return self.run_group_batch(mode, b, &mask);
        }
        for i in 0..u32::from(b.n) {
            let pass = bit_at(mask.as_ptr(), i);
            self.out[0] += i64::from(pass);
            if pass {
                self.out[1] += self.first_col(b, i);
            }
            self.out[2] += i64::from(bit_at(b.live, i));
        }
        Ok(())
    }
    fn groups_text(&mut self) -> String {
        sift_host::sort::sort_by(&mut self.groups[..], &mut |a, b| {
            let a0 = a.k0.as_deref().unwrap_or("~");
            let b0 = b.k0.as_deref().unwrap_or("~");
            a0.cmp(b0).then_with(|| {
                let a1 = a.k1.as_deref().unwrap_or("~");
                let b1 = b.k1.as_deref().unwrap_or("~");
                a1.cmp(b1)
            })
        });
        let mut s = String::new();
        for (i, g) in self.groups.iter().enumerate() {
            if i > 0 {
                s.push(';');
            }
            let p0 = g.k0.as_deref().unwrap_or("~");
            let p1 = if self.ncodes > 1 {
                g.k1.as_deref().unwrap_or("~")
            } else {
                ""
            };
            s.push_str(&format!("{p0}|{p1}={}", g.n));
        }
        s
    }
}
#[inline]
fn spec_value(v: &CSiftVec, i: u32) -> i64 {
    let idx = i as usize;
    unsafe {
        if v.vtype as u32 == SVEC_BOOL {
            let s = sift_pg_base::guard::opt_slice(v.data.cast::<u8>(), idx + 1);
            i64::from(s[idx])
        } else {
            v.data
                .cast::<u8>()
                .byte_add(idx * 8)
                .cast::<i64>()
                .read_unaligned()
        }
    }
}
#[inline]
fn child_int(es: &CSiftF2ElemStream, c: usize, e: u32) -> (bool, i64) {
    let v = unsafe {
        es.child_data[c]
            .cast::<u8>()
            .byte_add((e as usize) * 8)
            .cast::<i64>()
            .read_unaligned()
    };
    (bit_at(es.child_valid[c], e), v)
}
fn dict_str(d: &CSiftGranuleDict, code: u32) -> String {
    unsafe {
        let doff = sift_pg_base::guard::opt_slice(d.off, d.n as usize + 1);
        let o0 = doff[code as usize] as usize;
        let o1 = doff[code as usize + 1] as usize;
        let s = sift_pg_base::guard::opt_slice(d.bytes.cast::<u8>().byte_add(o0), o1 - o0);
        String::from_utf8_lossy(s).into_owned()
    }
}
fn view_str(es: &CSiftF2ElemStream, c: usize, e: u32) -> Option<String> {
    if !bit_at(es.child_valid[c], e) {
        return None;
    }
    let bytes = unsafe {
        let views_p: *const CStrViewRaw = es.child_data[c].cast();
        let views = sift_pg_base::guard::opt_slice(views_p, e as usize + 1);
        let v = &views[e as usize];
        if v.len <= 12 {
            let raw = sift_pg_base::guard::opt_slice(core::ptr::from_ref(v).cast::<u8>(), 16);
            &raw[4..4 + v.len as usize]
        } else {
            sift_pg_base::guard::opt_slice(v.tail_or_ptr as *const u8, v.len as usize)
        }
    };
    Some(String::from_utf8_lossy(bytes).into_owned())
}
fn check_fallback(
    want: &[u64; VEC_WORDS],
    got: &[u64; VEC_WORDS],
    n: u32,
) -> Result<(), SiftError> {
    for w in 0..((n + 63) / 64) as usize {
        if want[w] != got[w] {
            return Err(err_msg(format!(
                "the parents left to the heap differ in word {w}: {:x} and {:x}",
                got[w], want[w]
            )));
        }
    }
    Ok(())
}
fn check_weights(uin: &CSiftUnnestIn, weight: &[u32; VEC_LEN], n: u32) -> Result<(), SiftError> {
    let mut pidx = [0u32; VEC_LEN];
    let mut eidx = [0u32; VEC_LEN];
    let mut seen = [0u32; VEC_LEN];
    let mut unused = [0u64; VEC_WORDS];
    let mut cur = CSiftUnnestCursor::default();
    while !unsafe { sift_unnest_done(uin, &cur) } {
        let m = unsafe {
            sift_unnest_expand(
                uin,
                &mut cur,
                pidx.as_mut_ptr(),
                eidx.as_mut_ptr(),
                VEC_LEN as u32,
                unused.as_mut_ptr(),
            )
        };
        for &p in &pidx[..m as usize] {
            seen[p as usize] += 1;
        }
    }
    for p in 0..n as usize {
        if seen[p] != weight[p] {
            return Err(err_msg(format!(
                "parent {p} has weight {} and gives {} pairs",
                weight[p], seen[p]
            )));
        }
    }
    Ok(())
}
pub fn sql_f2_pull(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let index = RelGuard::open(
            arg_oid(fcinfo, 0)?,
            LOCK_ACCESS_SHARE,
            REL_OPEN_PG_INDEX,
            REL_CLOSE_INDEX,
            LOCK_ACCESS_SHARE,
        )?;
        let mode = arg_string(fcinfo, 1)?;
        let hint = arg_bool(fcinfo, 2)?;
        let preds = arg_text_array(fcinfo, 3)?;
        let group_att = arg_i32(fcinfo, 4)?;
        let (children, _) = arg_array_copy::<i32>(fcinfo, 5)?;
        let epreds = arg_text_array(fcinfo, 6)?;
        let rc = requests::Storage {
            relation: (index.raw()).cast(),
            kind: 0,
            ..Default::default()
        }
        .run()?;
        let schema = &*rc.schema.cast::<CF2tColSchema>();
        let first = rc.first.cast::<c_int>();
        let nleaves = rc.leaves.cast::<c_int>();
        let mut t = Box::new(PullTest::new());
        t.setup(
            schema, first, nleaves, &preds, group_att, &children, &epreds, hint,
        )?;
        if mode.starts_with("weights") && t.grp_buf[0].nchild > 0 {
            return Err(err_msg("weights read no element column"));
        }
        if mode == "codes" && t.ncodes == 0 {
            return Err(err_msg("codes count at least one text child"));
        }
        if !matches!(mode.as_str(), "rows" | "elems" | "codes" | "semi" | "any")
            && !mode.starts_with("weights")
        {
            return Err(err_msg(format!("unknown mode \"{mode}\"")));
        }
        let snap = pg_xact_ctx(8)?.snap;
        let bc = requests::BeginPull {
            relation: (index.raw()).cast(),
            snapshot: (snap).cast(),
            spec: ((&raw const t.spec).cast_mut()).cast(),
            ..Default::default()
        }
        .run()?;
        let pull = bc.pull;
        let run_res = (|| -> Result<CF2tPullStats, SiftError> {
            loop {
                let nc = requests::NextPull {
                    pull: (pull).cast(),
                    ..Default::default()
                }
                .run()?;
                if nc.batch.is_null() {
                    break;
                }
                let batch = &*nc.batch.cast::<CSiftF2ExtBatch>();
                t.run_batch(&mode, batch)?;
            }
            Ok(*sift_f2_pull_stats(pull).cast::<CF2tPullStats>())
        })();
        let mut ec = requests::EndPull {
            pull: (pull).cast(),
        };
        let _ = ec.call();
        let st = run_res?;
        let groups_str = t.groups_text();
        let v = [
            d_i64(t.out[0]),
            d_i64(t.out[1]),
            d_i64(t.out[2]),
            d_i64(t.out[3]),
            d_i64(t.fallback),
            datum_text(&groups_str)?,
            d_i64(st.partitions_skipped),
            d_i64(st.parts_skipped),
            d_i64(st.granules_key_skipped),
            d_i64(st.granules_zone_skipped),
            d_i64(st.granules_elem_skipped),
            d_i64(st.granules_elem_elided),
            d_i64(st.granules_read),
            d_i64(st.child_dict_granules),
            d_i64(st.child_str_granules),
            d_i64(st.child_chunks),
        ];
        Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 16])?))
    }
}
