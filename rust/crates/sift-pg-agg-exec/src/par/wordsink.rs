use crate::abi::spec::CSiftAggSpec;
use crate::abi::svec_typed::{SvecSlice, VecView};
use crate::abi::vec::CSiftBatchSel;
use crate::c::sift_host_limit_get;
use crate::common::agg_class_of_oid;
use crate::consts::{
    INT2OID, INT4OID, SAGG_AVG, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_SUM,
};
use crate::par::group::{CSiftParGroupBatch, SIFT_PAR_GROUP_MAX_KEYS};
use crate::par::group_key::{CSiftParGroupSpec, CSiftStrRef};
use crate::par::winpart::SIFT_ERR_SERIAL;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::agg::SIFT_STR_NULL;
use sift_pg_core::sys::runtime::shm_par::sift_err_fill;
const SIGN_FLIP: u64 = 1u64 << 63;
const NULL_WORD: u64 = u64::MAX;
const INLINE_BYTES: usize = 12;
use crate::abi::par::SIFT_PAR_WORD_AGGS;
pub use crate::consts::SIFT_PAR_GROUP_MAX_SUM;
pub use sift_pg_base::abi::consts::{SAGG_SRC_ATTR, SIFT_ERR_ARENA_FULL};
/// C-ABI mirror of `SiftParWordSlot` (`src/agg/par/ffi.h`, size 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParWordSlot {
    pub agg: i32,
    pub valid: bool,
    pub _pad0: [u8; 3],
}
/// C-ABI mirror of `SiftParWordShape` (`src/agg/par/ffi.h`, size 632).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftParWordShape {
    pub gs: CSiftParGroupSpec,
    pub nk: i32,
    pub nsum: i32,
    pub slot: [CSiftParWordSlot; SIFT_PAR_GROUP_MAX_SUM as usize],
    pub n_slot: [i8; SIFT_PAR_WORD_AGGS],
    pub v_slot: [i8; SIFT_PAR_WORD_AGGS],
}
sift_pg_base::from_zeros!(CSiftParWordShape);
#[inline]
const fn plain_col(c: &CSiftAggCol, via: u32) -> bool {
    if c.src == via {
        return c.derive == 0 && c.jleaf == 0;
    }
    c.src == SAGG_SRC_ATTR && c.derive == 0 && c.jleaf == 0 && c.scale == 0 && c.attno > 0
}
pub fn sift_par_word_shape(sp: &CSiftAggSpec, via: u32, attr_text: bool, sh: &mut CSiftParWordShape) -> bool {
    unsafe {
        let eligible = !sp.is_table
            && sp.parts.is_empty()
            && !sp.rows
            && sp.sets.count() == 0
            && sp.nbins == 0
            && sp.nderive == 0
            && sp.nfilters == 0
            && sp.lock_k == 0
            && !sp.affine
            && sp.jsonqual.is_null()
            && sp.vqual.is_null()
            && sp.text_indexoid == 0
            && sp.topk == 0;
        if !eligible {
            return false;
        }
        let (naggs, nkeys) = (sp.calls.count(), sp.keys.count());
        let max_keys = sift_host_limit_get(c"par_group_keys".as_ptr(), SIFT_PAR_GROUP_MAX_KEYS as i64) as i32;
        if !(1..=(SIFT_PAR_WORD_AGGS as i32)).contains(&naggs) || nkeys > max_keys {
            return false;
        }
        sh.nk = nkeys;
        let mut strs = 0u32;
        for (i, c) in sp.keys.iter().enumerate() {
            if !plain_col(c, via) {
                return false;
            }
            let cls = agg_class_of_oid(c.typid);
            if cls == SAGG_C_TEXT && (c.src == via || attr_text) {
                strs |= 1u32 << i;
            } else if cls != SAGG_C_I32 && cls != SAGG_C_I64 {
                return false;
            }
        }
        sh.gs.strs = strs;
        let max_sum = sift_host_limit_get(c"par_group_sums".as_ptr(), SIFT_PAR_GROUP_MAX_SUM as i64) as i32;
        let mut nsum = 0i32;
        for (j, a) in sp.calls[..naggs.max(0) as usize].iter().enumerate() {
            sh.n_slot[j] = -1;
            sh.v_slot[j] = -1;
            if a.fclause != 0 || a.nxcols != 0 {
                return false;
            }
            if a.kind == SAGG_COUNT_STAR {
                continue;
            }
            let sums = a.kind == SAGG_SUM || a.kind == SAGG_AVG;
            if !plain_col(&a.arg, via) || nsum + i32::from(sums) + 1 > max_sum {
                return false;
            }
            let typid = a.arg.typid;
            if a.kind != SAGG_COUNT && !(sums && (typid == INT2OID || typid == INT4OID)) {
                return false;
            }
            sh.slot[nsum as usize] = CSiftParWordSlot { agg: j as i32, valid: true, _pad0: [0; 3] };
            sh.n_slot[j] = nsum as i8;
            nsum += 1;
            if sums {
                sh.slot[nsum as usize] = CSiftParWordSlot { agg: j as i32, valid: false, _pad0: [0; 3] };
                sh.v_slot[j] = nsum as i8;
                nsum += 1;
            }
        }
        sh.nsum = nsum;
        sh.gs.nk = nkeys.max(1) as u8;
        sh.gs.nsum = nsum as u8;
        true
    }
}
#[derive(Debug)]
pub struct RsParWords {
    nk: usize,
    nsum: usize,
    strs: u32,
    slot_agg: Vec<usize>,
    slot_valid: Vec<bool>,
    cap: usize,
    n: usize,
    serial: bool,
    full: bool,
    key: [Vec<u64>; SIFT_PAR_GROUP_MAX_KEYS],
    sum: Vec<Vec<u64>>,
    str_ref: [Vec<CSiftStrRef>; SIFT_PAR_GROUP_MAX_KEYS],
    inl: [Vec<u8>; SIFT_PAR_GROUP_MAX_KEYS],
}
pub fn sift_rs_par_words_new(sh: &CSiftParWordShape, cap: u32) -> Box<RsParWords> {
    let nk = sh.nk as usize;
    let (gs_nk, strs, nsum) = (usize::from(sh.gs.nk), sh.gs.strs, sh.nsum as usize);
    let cap_u = cap as usize;
    let mut slot_agg = Vec::with_capacity(nsum);
    let mut slot_valid = Vec::with_capacity(nsum);
    for slot in &sh.slot[..nsum] {
        slot_agg.push(slot.agg as usize);
        slot_valid.push(slot.valid);
    }
    let key =
        core::array::from_fn(|j| if j < gs_nk && ((strs >> j) & 1) == 0 { vec![0u64; cap_u] } else { Vec::new() });
    let str_ref = core::array::from_fn(|j| {
        if j < gs_nk && ((strs >> j) & 1) != 0 {
            vec![CSiftStrRef { p: ptr::null(), len: 0 }; cap_u]
        } else {
            Vec::new()
        }
    });
    let inl = core::array::from_fn(|j| {
        if j < gs_nk && ((strs >> j) & 1) != 0 { vec![0u8; cap_u * INLINE_BYTES] } else { Vec::new() }
    });
    let sum = (0..nsum).map(|_| vec![0u64; cap_u]).collect();
    Box::new(RsParWords {
        nk,
        nsum,
        strs,
        slot_agg,
        slot_valid,
        cap: cap_u,
        n: 0,
        serial: false,
        full: false,
        key,
        sum,
        str_ref,
        inl,
    })
}
pub unsafe extern "C" fn sift_rs_par_words_drop(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsParWords>()) };
}
pub fn sift_rs_par_words_reset(w: &mut RsParWords) {
    w.n = 0;
    w.serial = false;
    w.full = false;
}
#[inline]
fn bit_valid(valid: Option<&[u64]>, r: usize) -> bool {
    valid.is_none_or(|w| ((w[r >> 6] >> (r & 63)) & 1) != 0)
}
fn map_svec(
    typed: Option<SvecSlice<'_>>,
    valid: Option<&[u64]>,
    rows: &[u16],
    dst: &mut [u64],
    null: u64,
    f: impl Fn(i64) -> Option<u64>,
) -> bool {
    macro_rules! run {
        ($xs:expr, $conv:expr) => {{
            for (out, &r) in dst.iter_mut().zip(rows) {
                let ru = usize::from(r);
                if !bit_valid(valid, ru) {
                    *out = null;
                } else if let Some(v) = f($conv($xs[ru])) {
                    *out = v;
                } else {
                    return false;
                }
            }
            true
        }};
    }
    match typed {
        Some(SvecSlice::Bool(xs)) => run!(xs, i64::from),
        Some(SvecSlice::I32(xs)) => run!(xs, i64::from),
        Some(SvecSlice::Dict32(xs)) => run!(xs, i64::from),
        Some(SvecSlice::I64(xs) | SvecSlice::Num64(xs)) => run!(xs, |v| v),
        Some(SvecSlice::F64(xs) | SvecSlice::Datum(xs)) => run!(xs, |v| v as i64),
        _ if rows.iter().any(|&r| bit_valid(valid, usize::from(r))) => false,
        _ => {
            dst.fill(null);
            true
        }
    }
}
pub fn sift_rs_par_words_sink(
    w: &mut RsParWords,
    sel: &CSiftBatchSel,
    keyvec: &[*mut CSiftVec],
    argvec: &[*mut CSiftVec],
) {
    unsafe {
        if w.serial || w.full {
            return;
        }
        let (n_raw, start) = (usize::from(sel.n_raw), w.n);
        if start + usize::from(sel.n_active) > w.cap {
            w.full = true;
            return;
        }
        let (mut rows_buf, mut count) = ([0u16; sift_vec::VEC_LEN], 0usize);
        for r in crate::views::SelView::new(sel).iter_active() {
            (rows_buf[count], count) = (r as u16, count + 1);
        }
        let (rows, end) = (&rows_buf[..count], start + count);
        if w.nk == 0 {
            w.key[0][start..end].fill(0);
        }
        for j in 0..w.nk {
            let v = VecView::with_len(&*keyvec[j], n_raw);
            let valid = v.valid();
            if ((w.strs >> j) & 1) != 0 {
                macro_rules! fill_strs {
                    ($get:expr) => {
                        for (off_i, &r_u16) in rows.iter().enumerate() {
                            let (idx, r) = (start + off_i, usize::from(r_u16));
                            w.str_ref[j][idx] = if !bit_valid(valid, r) {
                                CSiftStrRef { p: ptr::null(), len: SIFT_STR_NULL }
                            } else {
                                let bytes: &[u8] = $get(r);
                                let ptr = if bytes.len() <= INLINE_BYTES {
                                    let off = idx * INLINE_BYTES;
                                    w.inl[j][off..off + bytes.len()].copy_from_slice(bytes);
                                    w.inl[j][off..].as_ptr()
                                } else {
                                    bytes.as_ptr()
                                };
                                CSiftStrRef { p: ptr, len: bytes.len() as u32 }
                            };
                        }
                    };
                }
                match v.typed() {
                    Some(SvecSlice::Dict32(codes)) => {
                        let Some(dict) = v.dict() else {
                            w.serial = true;
                            return;
                        };
                        fill_strs!(|r: usize| dict.entry(codes[r] as usize));
                    }
                    Some(SvecSlice::StrView(views)) => fill_strs!(|r: usize| views[r].as_bytes()),
                    _ if rows.iter().any(|&r| bit_valid(valid, usize::from(r))) => {
                        w.serial = true;
                        return;
                    }
                    _ => w.str_ref[j][start..end].fill(CSiftStrRef { p: ptr::null(), len: SIFT_STR_NULL }),
                }
            } else if !map_svec(v.typed(), valid, rows, &mut w.key[j][start..end], NULL_WORD, |k| {
                let word = (k as u64) ^ SIGN_FLIP;
                (word != NULL_WORD).then_some(word)
            }) {
                w.serial = true;
                return;
            }
        }
        for m in 0..w.nsum {
            let v = VecView::with_len(&*argvec[w.slot_agg[m]], n_raw);
            let (valid, dst) = (v.valid(), &mut w.sum[m][start..end]);
            if w.slot_valid[m] {
                for (out, &r) in dst.iter_mut().zip(rows) {
                    *out = u64::from(bit_valid(valid, usize::from(r)));
                }
            } else if !map_svec(v.typed(), valid, rows, dst, 0, |val| Some(val as u64)) {
                w.serial = true;
                return;
            }
        }
        w.n = end;
    }
}
impl RsParWords {
    pub fn key_len(&self) -> usize {
        self.nk
    }
    pub fn arg_len(&self) -> usize {
        self.slot_agg.iter().copied().max().map_or(0, |m| m + 1)
    }
}
pub fn sift_rs_par_words_halted(w: &RsParWords) -> bool {
    w.serial || w.full
}
pub fn sift_rs_par_words_refused(
    w: &RsParWords,
    err: Option<&mut sift_pg_core::sys::runtime::shm_par::CShmErr>,
) -> bool {
    unsafe {
        let err = err.map_or(ptr::null_mut(), ptr::from_mut);
        if w.serial {
            sift_err_fill(err, SIFT_ERR_SERIAL, 0, 0, c"the NULL key word is the scan's".as_ptr());
            return true;
        }
        if w.full {
            sift_err_fill(
                err,
                SIFT_ERR_ARENA_FULL,
                0,
                0,
                c"the pairs of the item are more than the sink holds".as_ptr(),
            );
            return true;
        }
        false
    }
}
pub fn sift_rs_par_words_out(w: &RsParWords, out: &mut CSiftParGroupBatch) {
    out.n = w.n as u32;
    for j in 0..SIFT_PAR_GROUP_MAX_KEYS {
        out.key[j] = if w.key[j].is_empty() { ptr::null() } else { w.key[j].as_ptr() };
        out.str_vals[j] = if w.str_ref[j].is_empty() { ptr::null() } else { w.str_ref[j].as_ptr() };
    }
    for m in 0..w.nsum {
        out.arg[m] = w.sum[m].as_ptr();
    }
}
const _: () = {
    assert!(size_of::<CSiftParWordSlot>() == 8);
    assert!(offset_of!(CSiftParWordSlot, agg) == 0);
    assert!(offset_of!(CSiftParWordSlot, valid) == 4);
    assert!(size_of::<CSiftParWordShape>() == 632);
    assert!(offset_of!(CSiftParWordShape, gs) == 0);
    assert!(offset_of!(CSiftParWordShape, nk) == 80);
    assert!(offset_of!(CSiftParWordShape, nsum) == 84);
    assert!(offset_of!(CSiftParWordShape, slot) == 88);
    assert!(offset_of!(CSiftParWordShape, n_slot) == 600);
    assert!(offset_of!(CSiftParWordShape, v_slot) == 616);
    assert!(size_of::<CSiftParGroupBatch>() == 1040);
    assert!(offset_of!(CSiftParGroupBatch, n) == 0);
    assert!(offset_of!(CSiftParGroupBatch, key) == 8);
    assert!(offset_of!(CSiftParGroupBatch, str_vals) == 272);
    assert!(offset_of!(CSiftParGroupBatch, arg) == 528);
};
