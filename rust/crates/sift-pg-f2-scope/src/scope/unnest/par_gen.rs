use crate::f2::scope::unnest::dict_map::{dict_dim_1key, dict_dim_2key, dict_drv_active};
use crate::f2::scope::unnest::par::UnParSlotFull;
pub use crate::f2::scope::unnest::par::gen_types::*;
use crate::f2::scope::unnest::run::abi::*;
use crate::host::{
    agg_class_of_oid, sift_par_group_spec_holds, sift_par_unnest_shape, sift_rs_star_probe,
    sift_unnest_done, sift_unnest_expand,
};
use crate::shared::{
    CSiftParGroupBatch, CSiftParWordShape, CSiftStarDim, CSiftStrRef, CSiftStrView, CSiftUnnestIn,
    CSiftVec,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_SUM, SIFT_STR_NULL, SIFT_VEC_WORDS, SVEC_BOOL,
    SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use sift_f2_agg::two_scope::exec::fsum_of_double;
use sift_pg_base::abi::consts_shared::{SSC_F64, SSC_STR};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::shm_par::sift_err_fill;
use sift_planner::unnest_exec::CSiftUnnestCursor;
#[inline]
fn is_int_cls(typid: u32) -> bool {
    let c = agg_class_of_oid(typid);
    c == UN_CLS_I32 || c == UN_CLS_I64 || c == UN_CLS_BOOL
}
fn slot_to_src(u: &CUnRun, ps: c_int, typid: u32) -> Option<CUnParSrc> {
    unsafe {
        let (p, x, spec) = (&*u.pipe, &*u.x, &*u.spec);
        let cls = agg_class_of_oid(typid);
        if ps < 0 {
            return None;
        }
        if ps < u.ncols {
            if opt_slice(u.cols, u.ncols as usize)[ps as usize].json {
                return None;
            }
            return Some(CUnParSrc {
                kind: UPS_ATTR,
                slot: ps,
                pay: 0,
                typid,
                is_str: cls == UN_CLS_TEXT,
            });
        }
        if ps < u.ncols + u.nel {
            return Some(CUnParSrc {
                kind: UPS_ELEM,
                slot: ps - u.ncols,
                pay: 0,
                typid,
                is_str: cls == UN_CLS_TEXT,
            });
        }
        if ps < u.ncols + u.nel + spec.nderive {
            let dk = (ps - (u.ncols + u.nel)) as usize;
            if !dict_drv_active(u, dk) {
                return None;
            }
            return Some(CUnParSrc {
                kind: UPS_DERIVE,
                slot: dk as i32,
                pay: 0,
                typid,
                is_str: cls == UN_CLS_TEXT,
            });
        }
        for d in 0..(p.ndims.max(0) as usize) {
            if ps >= p.pay_slot[d] && ps < p.pay_slot[d] + x.dim[d].npay {
                if cls != UN_CLS_I32
                    && cls != UN_CLS_I64
                    && cls != UN_CLS_BOOL
                    && cls != UN_CLS_F64
                    && cls != UN_CLS_TEXT
                {
                    return None;
                }
                return Some(CUnParSrc {
                    kind: UPS_DIM,
                    slot: d as i32,
                    pay: ps - p.pay_slot[d],
                    typid,
                    is_str: cls == UN_CLS_TEXT,
                });
            }
        }
        None
    }
}
pub(super) fn build_par_plan(
    u_ptr: *const CUnRun,
    sh: &mut CSiftParWordShape,
) -> Option<UnParPlan> {
    if u_ptr.is_null() {
        return None;
    }
    let u = unsafe { &*u_ptr };
    if u.pipe.is_null() {
        return None;
    }
    let (sp, p, x) = unsafe { (&*u.spec, &*u.pipe, &*u.x) };
    let max_keys = unsafe {
        crate::c::sift_host_limit_get(c"par_group_keys".as_ptr(), SIFT_PAR_GROUP_MAX_KEYS as i64)
    } as c_int;
    if sp.is_table
        || sp.nparts != 0
        || sp.rows
        || sp.nsets != 0
        || sp.nfilters != 0
        || sp.lock_k != 0
        || sp.affine
        || !sp.jsonqual.is_null()
        || sp.text_indexoid != 0
        || sp.naggs < 0
        || (sp.naggs == 0 && sp.nkeys == 0)
        || sp.naggs > SIFT_PAR_WORD_AGGS as c_int
        || sp.topk != 0
        || sp.nkeys > max_keys
        || x.series.lo > 0
        || x.elem.semi
        || !x.resid.is_null()
        || !x.jexpr.is_null()
        || x.ndims > SIFT_STAR_MAX_DIMS as c_int
        || !p.rows.is_null()
        || u.ncols > 16
    {
        return None;
    }
    *sh = FromZeros::new_zeroed();
    sh.nk = sp.nkeys;
    let mut plan = UnParPlan {
        nk: sp.nkeys as usize,
        nsum: 0,
        naggs: sp.naggs as usize,
        strs_mask: 0,
        key: [CUnParSrc::default(); SIFT_PAR_GROUP_MAX_KEYS],
        agg: [CUnParAgg::default(); SIFT_PAR_WORD_AGGS],
        ndims: x.ndims as usize,
        dim: [ptr::null(); SIFT_STAR_MAX_DIMS],
        dmode: [0; SIFT_STAR_MAX_DIMS],
        dnkeys: [0; SIFT_STAR_MAX_DIMS],
        dkey: [[CUnParSrc::default(); SIFT_STAR_MAX_KEYS]; SIFT_STAR_MAX_DIMS],
        dict_dim_mask: 0,
        parent_dim_mask: 0,
    };
    for d in 0..(x.ndims as usize) {
        let xd = &x.dim[d];
        let dp = p.dim[d];
        let Some(dim_ref) = (unsafe { dp.as_ref() }) else {
            return None;
        };
        let mode = dim_ref.shape.mode;
        if (mode != UN_J_LEFT_EQUI && mode != UN_J_INNER_EQUI)
            || !x.on[d].is_null()
            || !p.found[d].is_null()
            || p.nparts[d] != 1
            || xd.first_row
            || xd.probed
        {
            return None;
        }
        plan.dim[d] = dp;
        plan.dmode[d] = mode;
        plan.dnkeys[d] = xd.nkeys as usize;
        if dict_dim_1key(u, d) {
            plan.dict_dim_mask |= 1u32 << d;
            continue;
        }
        let mut all_attr = xd.nkeys > 0;
        for k in 0..(xd.nkeys as usize) {
            if agg_class_of_oid(xd.ftype[k]) != UN_CLS_TEXT && !is_int_cls(xd.ftype[k]) {
                return None;
            }
            if xd.kx[k] == 0 {
                let src = slot_to_src(u, p.fslot[d][k], xd.ftype[k])?;
                all_attr &= src.kind == UPS_ATTR;
                plan.dkey[d][k] = src;
            } else {
                let (_aslot, _ak, ek) = dict_dim_2key(u, d)?;
                if k as c_int != ek {
                    return None;
                }
                plan.dkey[d][k] = CUnParSrc {
                    kind: UPS_DIM_KEXPR,
                    slot: d as i32,
                    pay: 0,
                    typid: xd.ftype[k],
                    is_str: agg_class_of_oid(xd.ftype[k]) == UN_CLS_TEXT,
                };
                all_attr = false;
            }
        }
        if all_attr {
            plan.parent_dim_mask |= 1u32 << d;
        }
    }
    let key_slots = unsafe { opt_slice(p.key_slot, sp.nkeys as usize) };
    for (i, c) in unsafe { opt_slice(sp.key, sp.nkeys as usize) }
        .iter()
        .enumerate()
    {
        let cls = agg_class_of_oid(c.typid);
        if unsafe { sift_agg_key_generic(u.spec, c) } {
            return None;
        }
        plan.key[i] = slot_to_src(u, key_slots[i], c.typid)?;
        if cls == UN_CLS_TEXT {
            sh.gs.strs |= 1u32 << i;
        } else if !is_int_cls(c.typid) {
            return None;
        }
    }
    let (mut wm, mut hm, mut exact_f) = (0, 0, false);
    u_pg_globals(&mut wm, &mut hm, &mut exact_f);
    let max_sums = unsafe {
        crate::c::sift_host_limit_get(c"par_group_sums".as_ptr(), GROUP_SUM_SLOTS as i64)
    } as i32;
    let arg_slots = unsafe { opt_slice(p.arg_slot, sp.naggs as usize) };
    for (j, a) in unsafe { opt_slice(sp.agg, sp.naggs as usize) }
        .iter()
        .enumerate()
    {
        sh.n_slot[j] = -1;
        sh.v_slot[j] = -1;
        if a.fclause != 0 || a.nxcols != 0 {
            return None;
        }
        let pa = &mut plan.agg[j];
        pa.kind = a.kind;
        pa.n_slot = -1;
        pa.v_slot = -1;
        if a.kind == SAGG_COUNT_STAR {
            continue;
        }
        pa.src = slot_to_src(u, arg_slots[j], a.arg.typid)?;
        if a.kind == SAGG_COUNT {
            if sh.nsum + 1 > max_sums {
                return None;
            }
            pa.n_slot = sh.nsum as i8;
            sh.n_slot[j] = sh.nsum as i8;
            sh.nsum += 1;
            continue;
        }
        if a.kind != SAGG_SUM && a.kind != SAGG_AVG {
            return None;
        }
        if a.arg.typid == UN_OID_FLOAT8 {
            if exact_f || sh.nsum + 4 > max_sums {
                return None;
            }
            pa.is_float = true;
            pa.v_slot = sh.nsum as i8;
            sh.v_slot[j] = sh.nsum as i8;
            sh.gs.float_sums |= 1u64 << sh.nsum;
            sh.gs.avg_sums |= u64::from(a.kind == SAGG_AVG) << sh.nsum;
            sh.nsum += 4;
        } else if a.arg.typid == UN_OID_INT8 {
            if sh.nsum + 3 > max_sums {
                return None;
            }
            pa.is_wide = true;
            pa.n_slot = sh.nsum as i8;
            sh.n_slot[j] = sh.nsum as i8;
            sh.nsum += 1;
            pa.v_slot = sh.nsum as i8;
            sh.v_slot[j] = sh.nsum as i8;
            sh.gs.wide_sums |= 1u64 << sh.nsum;
            sh.nsum += 2;
        } else if a.arg.typid == UN_OID_INT2 || a.arg.typid == UN_OID_INT4 {
            if sh.nsum + 2 > max_sums {
                return None;
            }
            pa.n_slot = sh.nsum as i8;
            sh.n_slot[j] = sh.nsum as i8;
            sh.nsum += 1;
            pa.v_slot = sh.nsum as i8;
            sh.v_slot[j] = sh.nsum as i8;
            sh.nsum += 1;
        } else {
            return None;
        }
    }
    sh.gs.nk = sp.nkeys.max(1) as u8;
    sh.gs.nsum = sh.nsum as u8;
    plan.nsum = sh.nsum as usize;
    plan.strs_mask = u64::from(sh.gs.strs);
    if !unsafe { sift_par_group_spec_holds(&sh.gs) } {
        return None;
    }
    Some(plan)
}
pub(crate) unsafe fn sift_f2_unnest_par_ok(u_ptr: *const CUnRun) -> bool {
    if u_ptr.is_null() {
        return false;
    }
    let u = unsafe { &*u_ptr };
    let mut sh: CSiftParWordShape = FromZeros::new_zeroed();
    if unsafe { sift_par_unnest_shape(u.spec, &raw mut sh) } {
        return true;
    }
    build_par_plan(u_ptr.cast(), &mut sh).is_some()
}
#[inline]
fn read_typed_cell(data: *const u8, vtype: u32, idx: usize) -> (bool, i64, f64, CSiftStrRef) {
    let empty = CSiftStrRef {
        p: ptr::null(),
        len: 0,
    };
    unsafe {
        let raw = opt_slice(data, (idx + 1) * 16);
        match vtype {
            SVEC_STRVIEW => {
                let p: *const CSiftStrView = data.cast();
                let svs = opt_slice(p, idx + 1);
                (true, 0, 0.0, str_view_ref(&svs[idx]))
            }
            SVEC_F64 => {
                let bytes: [u8; 8] = raw[idx * 8..idx * 8 + 8].try_into().unwrap_or([0; 8]);
                (true, 0, f64::from_ne_bytes(bytes), empty)
            }
            SVEC_I32 => {
                let bytes: [u8; 4] = raw[idx * 4..idx * 4 + 4].try_into().unwrap_or([0; 4]);
                (true, i64::from(i32::from_ne_bytes(bytes)), 0.0, empty)
            }
            SVEC_BOOL => (true, i64::from(raw[idx]), 0.0, empty),
            _ => {
                let bytes: [u8; 8] = raw[idx * 8..idx * 8 + 8].try_into().unwrap_or([0; 8]);
                (true, i64::from_ne_bytes(bytes), 0.0, empty)
            }
        }
    }
}
fn dim_pay_read(dim: &CSiftStarDim, pay: usize, row: usize) -> (bool, i64, f64, CSiftStrRef) {
    unsafe {
        let is_null = if dim.dense {
            let dnull = dim.dnull[pay];
            let wi = row >> 6;
            !dnull.is_null() && ((opt_slice(dnull, wi + 1)[wi] >> (row & 63)) & 1) != 0
        } else {
            let nc = dim.null[dim.shape.nkeys as usize + pay];
            !nc.is_null() && opt_slice(nc, row + 1)[row] != 0
        };
        if is_null {
            return (
                false,
                0,
                0.0,
                CSiftStrRef {
                    p: ptr::null(),
                    len: 0,
                },
            );
        }
        let bits = if dim.dense {
            sift_pg_agg_plan::plan::abi::star::star_dense_bits(dim, pay, row as u32)
        } else {
            opt_slice(dim.col[dim.shape.nkeys as usize + pay], row + 1)[row]
        };
        let cls = dim.shape.pcls[pay];
        if cls == SSC_STR {
            let len = if dim.dense {
                opt_slice(dim.dlen[pay], row + 1)[row]
            } else {
                opt_slice(dim.len[dim.shape.nkeys as usize + pay], row + 1)[row]
            };
            let p = dim.arena.cast::<u8>().byte_add(bits as usize);
            (true, 0, 0.0, CSiftStrRef { p, len })
        } else if cls == SSC_F64 {
            (
                true,
                0,
                f64::from_bits(bits),
                CSiftStrRef {
                    p: ptr::null(),
                    len: 0,
                },
            )
        } else {
            (
                true,
                bits as i64,
                0.0,
                CSiftStrRef {
                    p: ptr::null(),
                    len: 0,
                },
            )
        }
    }
}
fn read_src_cell(
    plan: &UnParPlan,
    sl: &UnParSlotFull,
    s: &CUnParSrc,
    pidx: u32,
    eidx: u32,
    match_arr: &[u32; SIFT_STAR_MAX_DIMS],
) -> (bool, i64, f64, CSiftStrRef) {
    unsafe {
        let empty = CSiftStrRef {
            p: ptr::null(),
            len: 0,
        };
        let (v, idx) = match s.kind {
            UPS_ATTR => (&sl.base.col[s.slot as usize], pidx as usize),
            UPS_ELEM => {
                if eidx == SIFT_UNNEST_NONE {
                    return (false, 0, 0.0, empty);
                }
                (&sl.base.elem[s.slot as usize], eidx as usize)
            }
            UPS_DERIVE => {
                let code = if eidx == SIFT_UNNEST_NONE {
                    sl.dict_n as usize
                } else {
                    opt_slice(sl.dict_codes, eidx as usize + 1)[eidx as usize] as usize
                };
                let dk = s.slot as usize;
                let wi = code >> 6;
                if ((opt_slice(sl.drv_valid[dk], wi + 1)[wi] >> (code & 63)) & 1) == 0 {
                    return (false, 0, 0.0, empty);
                }
                return read_typed_cell(sl.drv_data[dk].cast(), sl.drv_type[dk], code);
            }
            UPS_DIM => {
                let d = s.slot as usize;
                let row = match_arr[d];
                if row == 0 {
                    return (false, 0, 0.0, empty);
                }
                return dim_pay_read(&*plan.dim[d], s.pay as usize, (row - 1) as usize);
            }
            _ => return (false, 0, 0.0, empty),
        };
        let wi = idx >> 6;
        let valid = v.all_valid
            || v.valid.is_null()
            || ((opt_slice(v.valid, wi + 1)[wi] >> (idx & 63)) & 1) != 0;
        if !valid {
            return (false, 0, 0.0, empty);
        }
        if v.r#type == SVEC_DICT32 {
            let d = &*v.dict.cast::<CSiftGranuleDict>();
            let code = v
                .data
                .cast::<u8>()
                .byte_add(idx * 4)
                .cast::<u32>()
                .read_unaligned() as usize;
            let doff = opt_slice(d.off, code + 2);
            let off0 = doff[code] as usize;
            let off1 = doff[code + 1] as usize;
            let ptr = d.bytes.cast::<u8>().byte_add(off0);
            return (
                true,
                0,
                0.0,
                CSiftStrRef {
                    p: ptr,
                    len: (off1 - off0) as u32,
                },
            );
        }
        read_typed_cell(v.data, v.r#type, idx)
    }
}
fn finish_probe_vec(
    w: &mut UnParWorker,
    k: usize,
    is_str: bool,
    m: usize,
    all_valid: bool,
) -> bool {
    w.dkey_v[k] = CSiftVec {
        data: if is_str {
            w.dkey_s[k].as_mut_ptr().cast()
        } else {
            w.dkey_i[k].as_mut_ptr().cast()
        },
        valid: w.dkey_valid[k].as_mut_ptr(),
        sel: ptr::null_mut(),
        len: m as u16,
        all_valid,
        dense: true,
        r#type: if is_str { SVEC_STRVIEW } else { SVEC_I64 },
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
    true
}
fn build_probe_vec(
    plan: &UnParPlan,
    w: &mut UnParWorker,
    sl: &UnParSlotFull,
    k: usize,
    src: &CUnParSrc,
    m: usize,
) -> bool {
    unsafe {
        w.dkey_valid[k].fill(0);
        let mut all_valid = true;
        if src.kind == UPS_DIM_KEXPR {
            let ke = &sl.kexpr[src.slot as usize];
            if !ke.active
                || (ke.r#type != SVEC_STRVIEW
                    && ke.r#type != SVEC_I32
                    && ke.r#type != SVEC_I64
                    && ke.r#type != SVEC_BOOL)
            {
                return false;
            }
            let is_str = ke.r#type == SVEC_STRVIEW;
            let ncodes = sl.dict_n as usize + 1;
            let ke_valid = opt_slice(ke.valid, ncodes.div_ceil(64));
            let dict_codes = opt_slice(sl.dict_codes, sl.base.nelems as usize);
            for i in 0..m {
                let e = w.eidx[i];
                let code = if e == SIFT_UNNEST_NONE {
                    sl.dict_n as usize
                } else {
                    dict_codes[e as usize] as usize
                };
                if ((ke_valid[code >> 6] >> (code & 63)) & 1) != 0 {
                    w.dkey_valid[k][i >> 6] |= 1u64 << (i & 63);
                    if is_str {
                        let ke_svs_p: *const CSiftStrView = ke.data.cast();
                        w.dkey_s[k][i] = opt_slice(ke_svs_p, ncodes)[code];
                    } else if ke.r#type == SVEC_I32 {
                        w.dkey_i[k][i] = i64::from(
                            ke.data
                                .cast::<u8>()
                                .byte_add(code * 4)
                                .cast::<i32>()
                                .read_unaligned(),
                        );
                    } else if ke.r#type == SVEC_BOOL {
                        w.dkey_i[k][i] = i64::from(opt_slice(ke.data.cast::<u8>(), ncodes)[code]);
                    } else {
                        let mut val = 0i64;
                        let cp = ke.width.min(8);
                        sift_pg_base::guard::copy_opt(
                            ke.data.cast::<u8>().byte_add(code * ke.width),
                            (&raw mut val).cast::<u8>(),
                            cp,
                        );
                        w.dkey_i[k][i] = val;
                    }
                } else {
                    all_valid = false;
                }
            }
            return finish_probe_vec(w, k, is_str, m, all_valid);
        }
        if src.kind == UPS_ATTR || src.kind == UPS_ELEM || src.kind == UPS_DERIVE {
            let dummy = [0u32; SIFT_STAR_MAX_DIMS];
            for i in 0..m {
                let (ok, iv, _fv, sr) = read_src_cell(plan, sl, src, w.pidx[i], w.eidx[i], &dummy);
                if ok {
                    w.dkey_valid[k][i >> 6] |= 1u64 << (i & 63);
                    if src.is_str {
                        w.dkey_s[k][i] = make_str_view(sr.p, sr.len);
                    } else {
                        w.dkey_i[k][i] = iv;
                    }
                } else {
                    all_valid = false;
                }
            }
            return finish_probe_vec(w, k, src.is_str, m, all_valid);
        }
        false
    }
}
unsafe fn star_probe_check_multi(
    dim_p: *const CSiftStarDim,
    n: u16,
    active: *const u64,
    keys: &[*const CSiftVec; SIFT_STAR_MAX_KEYS],
    nkeys: usize,
    out_match: *mut u32,
) -> bool {
    unsafe {
        let mut pr: crate::shared::CSiftStarProbe = FromZeros::new_zeroed();
        pr.n = n;
        pr.active = active;
        for k in 0..nkeys {
            pr.key[k] = keys[k];
        }
        sift_rs_star_probe(&*dim_p, &pr, out_match);
        let dim = &*dim_p;
        if !dim.unique_keys {
            let nu = n as usize;
            let active_s = opt_slice(active, nu.div_ceil(64));
            let match_s = opt_slice(out_match, nu);
            let next_s = opt_slice(dim.next, dim.nrows as usize);
            for (i, &m) in match_s.iter().enumerate() {
                if ((active_s[i >> 6] >> (i & 63)) & 1) != 0
                    && m != 0
                    && next_s[(m - 1) as usize] != 0
                {
                    return true;
                }
            }
        }
        false
    }
}
#[inline]
unsafe fn set_worker_err(err: *mut c_void, code: u32, msg: *const c_char) {
    unsafe { sift_err_fill(err.cast(), code, 0, 0, msg) };
}
pub(super) fn par_gen_fill(
    plan: &UnParPlan,
    left: bool,
    w: &mut UnParWorker,
    sl: &UnParSlotFull,
    out_raw: *mut CSiftParGroupBatch,
    err: *mut c_void,
) -> bool {
    unsafe {
        if sl.serial_only {
            set_worker_err(err, SIFT_ERR_SERIAL, c"non-dict granule".as_ptr());
            return false;
        }
        let (mut pmask, mut pm_bits) = (sl.base.mask, plan.parent_dim_mask);
        while pm_bits != 0 {
            let d = pm_bits.trailing_zeros() as usize;
            pm_bits &= pm_bits - 1;
            let mut kptrs = [ptr::null::<CSiftVec>(); SIFT_STAR_MAX_KEYS];
            for (k, slot) in kptrs.iter_mut().enumerate().take(plan.dnkeys[d]) {
                *slot = &sl.base.col[plan.dkey[d][k].slot as usize];
            }
            if star_probe_check_multi(
                plan.dim[d],
                sl.base.n as u16,
                pmask.as_ptr(),
                &kptrs,
                plan.dnkeys[d],
                w.pmatch[d].as_mut_ptr(),
            ) {
                set_worker_err(err, SIFT_ERR_SERIAL, c"multi-match dimension key".as_ptr());
                return false;
            }
            if plan.dmode[d] == UN_J_INNER_EQUI {
                for r in 0..(sl.base.n as usize) {
                    if w.pmatch[d][r] == 0 {
                        pmask[r >> 6] &= !(1u64 << (r & 63));
                    }
                }
            }
        }
        let lay = sift_abi::ffi::CSiftArrayLayout {
            n_parents: sl.base.n,
            n_elems: sl.base.nelems,
            block_elem_off: sl.base.block_off.as_ptr(),
            lengths: sl.base.lengths.as_ptr(),
            offsets: sl.base.offsets.as_ptr(),
        };
        let un_in = CSiftUnnestIn {
            lay: &lay,
            parent_mask: pmask.as_ptr(),
            elem_mask: sl.base.emask,
            poison: ptr::null(),
            doc_valid: sl.base.doc_valid.as_ptr(),
            left,
        };
        let mut cur = CSiftUnnestCursor::default();
        let mut none = [0u64; SIFT_VEC_WORDS];
        let mut out_n = 0usize;
        while !sift_unnest_done(&un_in, &cur) {
            let m = sift_unnest_expand(
                &un_in,
                &mut cur,
                w.pidx.as_mut_ptr(),
                w.eidx.as_mut_ptr(),
                UNNEST_BATCH_ROWS,
                none.as_mut_ptr(),
            ) as usize;
            if m == 0 {
                continue;
            }
            let words = m.div_ceil(64);
            w.active.fill(0);
            for i in 0..m {
                w.active[i >> 6] |= 1u64 << (i & 63);
            }
            for d in 0..plan.ndims {
                if ((plan.dict_dim_mask >> d) & 1) != 0 {
                    if ((sl.dict_dim_mask >> d) & 1) == 0 {
                        set_worker_err(err, SIFT_ERR_SERIAL, c"missing dict dim".as_ptr());
                        return false;
                    }
                    let ncodes = sl.dict_n as usize + 1;
                    let dict_codes = opt_slice(sl.dict_codes, sl.base.nelems as usize);
                    let dim_rows = opt_slice(sl.dim_row[d], ncodes);
                    let dim_multis = opt_slice(sl.dim_multi[d], ncodes);
                    for i in 0..m {
                        let e = w.eidx[i];
                        let code = if e == SIFT_UNNEST_NONE {
                            sl.dict_n as usize
                        } else {
                            dict_codes[e as usize] as usize
                        };
                        w.match_buf[d][i] = dim_rows[code];
                        if dim_multis[code] != 0 {
                            set_worker_err(
                                err,
                                SIFT_ERR_SERIAL,
                                c"multi-match dimension key".as_ptr(),
                            );
                            return false;
                        }
                    }
                } else if ((plan.parent_dim_mask >> d) & 1) != 0 {
                    for i in 0..m {
                        w.match_buf[d][i] = w.pmatch[d][w.pidx[i] as usize];
                    }
                } else {
                    let mut kptrs = [ptr::null::<CSiftVec>(); SIFT_STAR_MAX_KEYS];
                    for (k, kptr) in kptrs.iter_mut().enumerate().take(plan.dnkeys[d]) {
                        if !build_probe_vec(plan, w, sl, k, &plan.dkey[d][k], m) {
                            set_worker_err(err, SIFT_ERR_SERIAL, c"unsupported probe key".as_ptr());
                            return false;
                        }
                        *kptr = ptr::addr_of!(w.dkey_v[k]);
                    }
                    if star_probe_check_multi(
                        plan.dim[d],
                        m as u16,
                        w.active.as_ptr(),
                        &kptrs,
                        plan.dnkeys[d],
                        w.match_buf[d].as_mut_ptr(),
                    ) {
                        set_worker_err(err, SIFT_ERR_SERIAL, c"multi-match dimension key".as_ptr());
                        return false;
                    }
                }
                if plan.dmode[d] == UN_J_INNER_EQUI {
                    for i in 0..m {
                        if w.match_buf[d][i] == 0 {
                            w.active[i >> 6] &= !(1u64 << (i & 63));
                        }
                    }
                }
            }
            for ww in 0..words {
                let mut bits = w.active[ww];
                while bits != 0 {
                    let i = ww * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if out_n >= UNNEST_PAIR_CAPACITY {
                        set_worker_err(
                            err,
                            SIFT_ERR_ARENA_FULL,
                            c"the pairs of the item are more than the sink holds".as_ptr(),
                        );
                        return false;
                    }
                    let mut pmatch = [0u32; SIFT_STAR_MAX_DIMS];
                    for (slot, mbuf) in pmatch.iter_mut().zip(w.match_buf.iter()).take(plan.ndims) {
                        *slot = mbuf[i];
                    }
                    if plan.nk == 0 {
                        w.key[0][out_n] = 0;
                    }
                    for j in 0..plan.nk {
                        let (ok, iv, _fv, sr) =
                            read_src_cell(plan, sl, &plan.key[j], w.pidx[i], w.eidx[i], &pmatch);
                        if ((plan.strs_mask >> j) & 1) != 0 {
                            w.str_buf[j][out_n] = if ok {
                                sr
                            } else {
                                CSiftStrRef {
                                    p: ptr::null(),
                                    len: SIFT_STR_NULL,
                                }
                            };
                        } else {
                            let kw = if ok {
                                (iv as u64) ^ GROUP_SIGN_BIT
                            } else {
                                GROUP_NULL_WORD
                            };
                            if ok && kw == GROUP_NULL_WORD {
                                set_worker_err(
                                    err,
                                    SIFT_ERR_SERIAL,
                                    c"the NULL key word is the scan's".as_ptr(),
                                );
                                return false;
                            }
                            w.key[j][out_n] = kw;
                        }
                    }
                    for a in 0..plan.naggs {
                        let pa = &plan.agg[a];
                        if pa.kind == SAGG_COUNT_STAR {
                            continue;
                        }
                        let (ok, iv, fv, _sr) =
                            read_src_cell(plan, sl, &pa.src, w.pidx[i], w.eidx[i], &pmatch);
                        if pa.kind == SAGG_COUNT {
                            w.arg[pa.n_slot as usize][out_n] = u64::from(ok);
                            continue;
                        }
                        if pa.is_float {
                            let acc = fsum_of_double(fv, i64::from(ok));
                            let vs = pa.v_slot as usize;
                            w.arg[vs][out_n] = acc.n as u64;
                            w.arg[vs + 1][out_n] = acc.v0;
                            w.arg[vs + 2][out_n] = acc.v1 as u64;
                            w.arg[vs + 3][out_n] = acc.aux as u64;
                        } else {
                            w.arg[pa.n_slot as usize][out_n] = u64::from(ok);
                            let vs = pa.v_slot as usize;
                            w.arg[vs][out_n] = if ok { iv as u64 } else { 0 };
                            if pa.is_wide {
                                w.arg[vs + 1][out_n] = if ok { (iv >> 63) as u64 } else { 0 };
                            }
                        }
                    }
                    out_n += 1;
                }
            }
        }
        let out = &mut *out_raw;
        out.n = out_n as u32;
        for (dst_k, (src_k, (dst_s, src_s))) in out.key.iter_mut().zip(
            w.key
                .iter()
                .zip(out.str_vals.iter_mut().zip(w.str_buf.iter())),
        ) {
            *dst_k = if src_k.is_empty() {
                ptr::null()
            } else {
                src_k.as_ptr()
            };
            *dst_s = if src_s.is_empty() {
                ptr::null()
            } else {
                src_s.as_ptr()
            };
        }
        for (dst_a, src_a) in out.arg[..plan.nsum]
            .iter_mut()
            .zip(w.arg[..plan.nsum].iter())
        {
            *dst_a = src_a.as_ptr();
        }
        true
    }
}
