//! Pure-Rust map-row decoding, list-cube attach/layout, and entity-batch
//! routing/cube runtime orchestration (replaces 100% of
//! `src/host_pg/f2_scope_pg_maps.c`).

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::shape::{scope_month_end, scope_month_first, scope_month_of};

use crate::c_host::sift_host_alloc;
use crate::f2a_cube_ffi::abi::{
    SiftScopeCubeAccC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeRowsFullC,
    sift_f2a_scope_node_at,
};
use crate::f2a_cube_ffi::cube::{sift_rs_f2a_scube_init, sift_scube_free};
use crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_scope_entity_month_cube;
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_node_hits_any, sift_rs_f2a_scope_node_refs,
};
use crate::f2a_cube_ffi::route::{
    sift_rs_f2a_scope_ent_route, sift_rs_f2a_scope_ent_route_gen, sift_rs_f2a_scope_member_keys,
};

use super::cfg_structs::{
    CChunkRef, CF2Store, CGranuleView, CRowBuf, CScopeCfgFull, CScopeMapMeasures, base_measures_of,
    sift_pg_decode_cols, sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_str_codes,
    sift_pg_granule_strs, sift_pg_rowbuf_is_group, sift_pg_slot_phys_direct,
    sift_pg_store_is_table,
};
use super::delta_rt::sift_pg_over_slot_part;
use super::map_cells::{CMapDispatch, CSiftGranuleDict, CSiftScopeMapMeasure, CSiftStrCell};
use super::mm_rt::map_phys_of;
use super::over_core::{CSiftMeasMask, span_has};
use super::pg_leaf::{
    sift_host_pg_mcxt_delete, sift_pg_debug1, sift_pg_invariant_fail, sift_pg_mcxt_switch,
};
use super::query_rt::sift_pg_over_slot_of;
use super::scope_caches::CSiftScopeSpan;
use super::scope_structs::{CScopeParts, CScopeSlot};

const SIFT_ENC_MASK: u16 = 0xff;
const SIFT_CENC_DICT_CODE: u16 = 5;
const SIFT_ENC_PART_DICT: u16 = 0x200;
const SIFT_SMETA_ENTITY_MONTH: u32 = 1 << 15;
const SIFT_SCOPE_L1_CAP: usize = 64;
const F2B_BM: u32 = 256;
const SIFT_F2S_NEED_TIME: u32 = 1 << 1;
const SIFT_F2S_NEED_ALL: u32 = 0x0f;
const SIFT_ROUTE_NONE: u32 = 0;

#[inline]
fn span_last_month(s: &CSiftScopeSpan) -> i32 {
    scope_month_of(if s.hi_open {
        i64::MAX
    } else {
        s.hi.wrapping_sub(1)
    })
}

#[inline]
fn span_holds_months(s: &CSiftScopeSpan, first: i32, last: i32) -> bool {
    let end = scope_month_end(last);
    let ends_by = end != i64::MIN && end <= s.hi;
    s.all || (s.lo <= scope_month_first(first) && (s.hi_open || ends_by))
}

#[inline]
pub(crate) fn scale_time(v: i64, unit: i64) -> i64 {
    if unit <= 1 { v } else { v.saturating_mul(unit) }
}

#[inline]
fn tag_exact(t: u8) -> bool {
    t == 0 || t == SIFT_COLTAG_JNULL
}

#[inline]
unsafe fn tag_clean(rb: &CRowBuf, lf: usize, i: usize) -> bool {
    if rb.tag.is_null() {
        return true;
    }
    let col = unsafe { *rb.tag.add(lf) };
    col.is_null() || unsafe { *col.add(i) } == 0
}

unsafe fn maps_have_key(
    maps: &CScopeMapMeasures,
    val_leaf: u16,
    s: *const c_char,
    len: u32,
) -> bool {
    if len == 0 || s.is_null() {
        return false;
    }
    let needle = unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) };
    for i in 0..usize::from(maps.n) {
        let m = &maps.entry[i];
        if m.val_leaf == val_leaf {
            let klen = unsafe { CStr::from_ptr(m.key.as_ptr().cast()) }.to_bytes();
            if klen == needle {
                return true;
            }
        }
    }
    false
}

/* ---- 1. map_rows hooks ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_map_rows_meta(
    p_ptr: *const c_void,
    r_ptr: *const c_void,
    nm: *mut i32,
    ent: *mut *const CSiftScopeMapMeasure,
    fm: *mut CSiftMeasMask,
    rn: *mut u32,
    bm: *mut i32,
    pm: *mut CSiftMeasMask,
    tl: *mut i32,
    tu: *mut i64,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    unsafe {
        if sc.map_meas.is_null() {
            *nm = 0;
            *ent = ptr::null();
        } else {
            *nm = i32::from((*sc.map_meas).n);
            *ent = (*sc.map_meas).entry.as_ptr();
        }
        *fm = CSiftMeasMask {
            w: sc.shape.float_meas.w,
        };
        *rn = if r_ptr.is_null() {
            0
        } else {
            (*r_ptr.cast::<SiftScopeRowsFullC>()).n
        };
        *bm = base_measures_of(sc);
        *pm = p.map_meas;
        *tl = sc.time_leaf;
        *tu = sc.time_unit;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_map_parent_phys(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    m_ptr: *const CSiftScopeMapMeasure,
    v_ptr: *const c_void,
    par_out: *mut i32,
    g_out: *mut i32,
    k_out: *mut i32,
    val_out: *mut i32,
    pd_out: *mut bool,
    hp_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let st = unsafe { &*p.store.cast::<CF2Store>() };
    let m = unsafe { &*m_ptr };
    let par = i32::from(unsafe { (*(*st.schema).cols.add(usize::from(m.val_leaf))).parent });
    unsafe { *par_out = par };
    match unsafe { map_phys_of(p_ptr, s_ptr, m, err) } {
        Ok(Some((g, k, v))) => {
            let gv = unsafe { &*v_ptr.cast::<CGranuleView>() };
            let chunks = unsafe { gv.hdr.add(1).cast::<CChunkRef>() };
            let enc = unsafe { (*chunks.add((k + 1) as usize)).enc };
            unsafe {
                *g_out = g;
                *k_out = k;
                *val_out = v;
                *hp_out = true;
                *pd_out = (enc & (SIFT_ENC_MASK | SIFT_ENC_PART_DICT))
                    == (SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT);
            }
            SiftStatus::Ok
        }
        Ok(None) => {
            unsafe {
                *g_out = -1;
                *k_out = -1;
                *val_out = -1;
                *hp_out = false;
                *pd_out = false;
            }
            SiftStatus::Ok
        }
        Err(e) => e,
    }
}

pub(crate) unsafe fn sift_f2b_hook_rows_set_meas(
    r_ptr: *mut c_void,
    slot: u16,
    out: *mut i64,
    nulls: *mut u8,
) {
    let r = unsafe { &mut *r_ptr.cast::<SiftScopeRowsFullC>() };
    r.meas[usize::from(slot)] = out;
    r.meas_null[usize::from(slot)] = nulls;
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_map_decode_group_prep(
    _p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    v_ptr: *const c_void,
    parent: i32,
    key: i32,
    eoff_o: *mut *mut u32,
    ne_o: *mut u32,
    hc: *mut bool,
    ipd: *mut bool,
    code_o: *mut *mut u32,
    kn_o: *mut *mut bool,
    keys_o: *mut *mut CSiftStrCell,
    gd: *mut CSiftGranuleDict,
    pd: *mut *const CMapDispatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let v = unsafe { &*v_ptr.cast::<CGranuleView>() };
    let nr = usize::from(unsafe { (*v.hdr).nrows });
    let mut len = vec![0i64; nr.max(1)];
    let mut lnl = vec![false; nr.max(1)];
    let eoff = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nr + 1) * size_of::<u32>(),
            0,
            false,
            err,
        )
    }
    .cast::<u32>();
    if eoff.is_null() {
        return SiftStatus::ErrOom;
    }
    let rs = unsafe { sift_pg_granule_ints(v, parent, len.as_mut_ptr(), lnl.as_mut_ptr(), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut acc = 0u32;
    unsafe { *eoff = 0 };
    for row in 0..nr {
        acc += if lnl[row] { 0 } else { len[row] as u32 };
        unsafe { *eoff.add(row + 1) = acc };
    }
    unsafe {
        *eoff_o = eoff;
        *ne_o = acc;
        *hc = false;
        *ipd = false;
        *code_o = ptr::null_mut();
        *kn_o = ptr::null_mut();
        *keys_o = ptr::null_mut();
        *pd = (*s_ptr.cast::<CScopeSlot>()).map_codes.cast();
    }
    if acc > 0 {
        let code = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (acc as usize) * size_of::<u32>(),
                0,
                false,
                err,
            )
        }
        .cast::<u32>();
        let kn = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                acc as usize,
                0,
                false,
                err,
            )
        }
        .cast::<bool>();
        if code.is_null() || kn.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut got = false;
        let rs = unsafe { sift_pg_granule_str_codes(v, key, code, kn, gd, &mut got, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if !got {
            let nbytes = (acc as usize) * size_of::<CSiftStrCell>();
            let raw =
                unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), nbytes, 0, false, err) };
            let keys = raw.cast::<CSiftStrCell>();
            if keys.is_null() {
                return SiftStatus::ErrOom;
            }
            let rs = unsafe { sift_pg_granule_strs(v, key, keys, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            unsafe { *keys_o = keys };
        } else {
            unsafe {
                *hc = true;
                *ipd = ((*gd).rest[0] & 0xff) != 0;
                *code_o = code;
                *kn_o = kn;
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_map_decode_val_col(
    v: *const c_void,
    vc: i32,
    flt: bool,
    vals: *mut i64,
    nl: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if flt {
        unsafe { sift_pg_granule_f8(v.cast(), vc, vals.cast(), nl, err) }
    } else {
        unsafe { sift_pg_granule_ints(v.cast(), vc, vals, nl, err) }
    }
}

pub(crate) unsafe fn sift_f2b_hook_map_log_probes(
    _is_codes: bool,
    _nslots: u32,
    _elements: u32,
    _probes: u64,
) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"sift scope map probes".as_ptr());
    }
}

pub(crate) unsafe fn sift_f2b_hook_map_slab_check_exact(
    p_ptr: *const c_void,
    rb_ptr: *const c_void,
    m_ptr: *const CSiftScopeMapMeasure,
    span_ptr: *const CSiftScopeSpan,
) -> bool {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let st = unsafe { &*p.store.cast::<CF2Store>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let rb = unsafe { &*rb_ptr.cast::<CRowBuf>() };
    let m = unsafe { &*m_ptr };
    let span = unsafe { &*span_ptr };
    let par = i32::from(unsafe { (*(*st.schema).cols.add(usize::from(m.val_leaf))).parent });
    let tl = sc.time_leaf;
    if !unsafe { sift_pg_rowbuf_is_group(rb_ptr, par) } {
        return false;
    }
    let par_u = par as usize;
    let kl_u = usize::from(m.key_leaf);
    let vl_u = usize::from(m.val_leaf);
    for r in 0..rb.n.max(0) as usize {
        if !span.all && tl >= 0 {
            let t_nl = unsafe { *(*rb.isnull.add(tl as usize)).add(r) };
            let t_v = scale_time(unsafe { *(*rb.i.add(tl as usize)).add(r) }, sc.time_unit);
            if t_nl || !span_has(span, t_v, false) {
                continue;
            }
        }
        if !tag_exact(unsafe { *(*rb.tag.add(par_u)).add(r) }) {
            return false;
        }
        let e0 = unsafe { *(*rb.estart.add(par_u)).add(r) } as usize;
        let e1 = unsafe { *(*rb.estart.add(par_u)).add(r + 1) } as usize;
        for e in e0..e1 {
            if !tag_exact(unsafe { *(*rb.tag.add(kl_u)).add(e) })
                || !tag_exact(unsafe { *(*rb.tag.add(vl_u)).add(e) })
            {
                return false;
            }
        }
    }
    true
}

pub(crate) unsafe fn sift_f2b_hook_map_slab_check_complete(
    p_ptr: *const c_void,
    rb_ptr: *const c_void,
    span_ptr: *const CSiftScopeSpan,
) -> bool {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let st = unsafe { &*p.store.cast::<CF2Store>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let rb = unsafe { &*rb_ptr.cast::<CRowBuf>() };
    let span = unsafe { &*span_ptr };
    if sc.map_meas.is_null() {
        return true;
    }
    let maps = unsafe { &*sc.map_meas };
    let tl = sc.time_leaf;
    for i in 0..usize::from(maps.n) {
        let m = &maps.entry[i];
        if !p.map_meas.test(u32::from(m.slot)) {
            continue;
        }
        let first = (0..i).all(|j| {
            !p.map_meas.test(u32::from(maps.entry[j].slot)) || maps.entry[j].val_leaf != m.val_leaf
        });
        if !first {
            continue;
        }
        let par = i32::from(unsafe { (*(*st.schema).cols.add(usize::from(m.val_leaf))).parent });
        if m.complete == 0 || !unsafe { sift_pg_rowbuf_is_group(rb_ptr, par) } {
            return false;
        }
        let par_u = par as usize;
        let kl_u = usize::from(m.key_leaf);
        let vl_u = usize::from(m.val_leaf);
        for r in 0..rb.n.max(0) as usize {
            if !span.all && tl >= 0 {
                let t_nl = unsafe { *(*rb.isnull.add(tl as usize)).add(r) };
                let t_v = scale_time(unsafe { *(*rb.i.add(tl as usize)).add(r) }, sc.time_unit);
                if t_nl || !span_has(span, t_v, false) {
                    continue;
                }
            }
            if !unsafe { tag_clean(rb, par_u, r) } {
                return false;
            }
            let e0 = unsafe { *(*rb.estart.add(par_u)).add(r) } as usize;
            let e1 = unsafe { *(*rb.estart.add(par_u)).add(r + 1) } as usize;
            for e in e0..e1 {
                if !unsafe { tag_clean(rb, kl_u, e) }
                    || !unsafe { tag_clean(rb, vl_u, e) }
                    || unsafe { *(*rb.isnull.add(kl_u)).add(e) }
                    || unsafe { *(*rb.isnull.add(vl_u)).add(e) }
                    || !unsafe {
                        maps_have_key(
                            maps,
                            m.val_leaf,
                            *(*rb.s.add(kl_u)).add(e),
                            *(*rb.slen.add(kl_u)).add(e),
                        )
                    }
                {
                    return false;
                }
            }
        }
    }
    true
}

pub(crate) unsafe fn sift_f2b_hook_map_slab_eval(
    p_ptr: *const c_void,
    rb_ptr: *const c_void,
    row: i32,
    m_slot: i32,
    value: *mut i64,
    isnull: *mut u8,
) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let st = unsafe { &*p.store.cast::<CF2Store>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let rb = unsafe { &*rb_ptr.cast::<CRowBuf>() };
    let idx = (m_slot - unsafe { base_measures_of(sc) }) as usize;
    let map = unsafe { &(*sc.map_meas).entry[idx] };
    let par =
        i32::from(unsafe { (*(*st.schema).cols.add(usize::from(map.val_leaf))).parent }) as usize;
    let kl_u = usize::from(map.key_leaf);
    let vl_u = usize::from(map.val_leaf);
    let kbytes = unsafe { CStr::from_ptr(map.key.as_ptr().cast()) }.to_bytes();
    unsafe {
        *value = 0;
        *isnull = 1;
    }
    if kbytes.is_empty() {
        return;
    }
    let e0 = unsafe { *(*rb.estart.add(par)).add(row as usize) } as usize;
    let e1 = unsafe { *(*rb.estart.add(par)).add((row + 1) as usize) } as usize;
    for e in e0..e1 {
        if unsafe { *(*rb.isnull.add(kl_u)).add(e) } {
            continue;
        }
        let slen = unsafe { *(*rb.slen.add(kl_u)).add(e) } as usize;
        if slen == kbytes.len() {
            let sp = unsafe { *(*rb.s.add(kl_u)).add(e) };
            let cur = unsafe { slice::from_raw_parts(sp.cast::<u8>(), slen) };
            if cur == kbytes {
                if unsafe { *(*rb.isnull.add(vl_u)).add(e) } {
                    return;
                }
                let is_flt = (sc.shape.float_meas.w[(m_slot as usize) >> 6]
                    & (1u64 << ((m_slot as usize) & 63)))
                    != 0;
                unsafe {
                    if is_flt {
                        *value = (*(*rb.f.add(vl_u)).add(e)).to_bits() as i64;
                    } else {
                        *value = *(*rb.i.add(vl_u)).add(e);
                    }
                    *isnull = 0;
                }
                return;
            }
        }
    }
}

/* ---- 3. ent_batch hooks ---- */

pub(crate) unsafe fn sift_f2b_hook_member_mask_run(
    p_ptr: *mut c_void,
    members: *const i64,
    n: u32,
    first: u32,
    ng: u32,
    keep: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let mut s_ptr: *mut c_void = ptr::null_mut();
    let mut local = 0u32;
    let rs = unsafe { sift_pg_over_slot_of(p_ptr, first, &mut s_ptr, &mut local, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let member_leaf = unsafe { (*p.sc).member_leaf };
    let mut leaf = -1i32;
    let rs = unsafe { sift_pg_slot_phys_direct(p_ptr, s_ptr, member_leaf, false, &mut leaf, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if leaf < 0 {
        unsafe { ptr::write_bytes(keep, 1, ng as usize) };
        return SiftStatus::Ok;
    }
    let (cx, old) =
        match unsafe { super::pg_leaf::enter_temp_mcxt(c"sift scope member filter".as_ptr(), err) }
        {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut part: *mut c_void = ptr::null_mut();
    let mut rs = unsafe { sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, err) };
    if rs == SiftStatus::Ok {
        rs = unsafe {
            super::members_scan_rt::member_mask_probe_rust(
                p_ptr, part, leaf, local, ng, members, n, keep, err,
            )
        };
    }
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
    rs
}

unsafe fn route_want_slots(
    p_ptr: *mut c_void,
    members: &[i64],
    err: *mut SiftErrBuf,
) -> Result<Option<Vec<bool>>, SiftStatus> {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    if p.meta.is_null() || p.n == 0 {
        return Ok(None);
    }
    let m = unsafe { &*p.meta };
    let mut rgen = 0u64;
    let mut use_er = false;
    if m.ent_route.len > 0 {
        let rs =
            unsafe { sift_rs_f2a_scope_ent_route_gen(p.meta.cast(), &mut rgen, &mut use_er, err) };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
    }
    let use_mk = !use_er && (m.pair_ckpt_v2.len > 0 || m.member_keys.len > 0);
    if !use_er && !use_mk {
        return Ok(None);
    }
    let mut all: Vec<i64> = Vec::new();
    let mut homes = [0i64; 64];
    for &mem in members {
        let mut nh = 0u32;
        if use_er {
            let mut rk = 0u32;
            let rs = unsafe {
                sift_rs_f2a_scope_ent_route(
                    p.meta.cast(),
                    mem,
                    homes.as_mut_ptr(),
                    64,
                    &mut nh,
                    &mut rk,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return Err(rs);
            }
            if rk == SIFT_ROUTE_NONE {
                continue;
            }
            if nh > 64 {
                return Ok(None);
            }
        } else {
            let rs = unsafe {
                sift_rs_f2a_scope_member_keys(
                    p.meta.cast(),
                    mem,
                    homes.as_mut_ptr(),
                    64,
                    &mut nh,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return Err(rs);
            }
            if nh == 0 || nh > 64 {
                return Ok(None);
            }
        }
        all.extend_from_slice(&homes[..nh as usize]);
    }
    let mut want = vec![false; p.n as usize];
    let mg = if use_er { rgen } else { m.hdr.max_part_gen };
    for i in 0..(p.n as usize) {
        if unsafe { (*p.s.add(i)).part_gen } > mg {
            want[i] = true;
        }
    }
    if !all.is_empty() {
        let mut sm = members.to_vec();
        sm.sort_unstable();
        all.sort_unstable();
        all.dedup();
        let mut refs = [unsafe { core::mem::zeroed::<SiftScopeGranRefC>() }; SIFT_SCOPE_L1_CAP];
        for &hk in &all {
            let mut sc_buf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
            let mut r_ptr: *const SiftScopeL2RootC = ptr::null();
            let rs = unsafe {
                sift_rs_f2a_scope_l2_find_ord(
                    p.meta,
                    hk,
                    &mut sc_buf,
                    ptr::null_mut(),
                    &mut r_ptr,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return Err(rs);
            }
            if r_ptr.is_null() {
                return Ok(None);
            }
            let r = unsafe { &*r_ptr };
            for ni in 0..r.l1_count {
                let mut nd_buf: SiftScopeL1NodeC = unsafe { core::mem::zeroed() };
                let rs = unsafe {
                    sift_f2a_scope_node_at(p.meta.cast(), r.l1_first + ni, &mut nd_buf, err)
                };
                if rs != SiftStatus::Ok {
                    return Err(rs);
                }
                let nd_ptr = &raw const nd_buf;
                let mut hits = false;
                let rs = unsafe {
                    sift_rs_f2a_scope_node_hits_any(
                        p.meta,
                        nd_ptr,
                        sm.as_ptr(),
                        sm.len() as u32,
                        &mut hits,
                        err,
                    )
                };
                if rs != SiftStatus::Ok {
                    return Err(rs);
                }
                if !hits {
                    continue;
                }
                let mut nr = 0u32;
                let rs = unsafe {
                    sift_rs_f2a_scope_node_refs(p.meta, nd_ptr, refs.as_mut_ptr(), &mut nr, err)
                };
                if rs != SiftStatus::Ok {
                    return Err(rs);
                }
                for rf in refs.iter().take(nr as usize) {
                    let mut sl_ptr: *mut c_void = ptr::null_mut();
                    let mut lg = 0u32;
                    let rs = unsafe {
                        sift_pg_over_slot_of(
                            p_ptr,
                            rf.global_granule_idx,
                            &mut sl_ptr,
                            &mut lg,
                            err,
                        )
                    };
                    if rs != SiftStatus::Ok {
                        return Err(rs);
                    }
                    if !sl_ptr.is_null() {
                        let idx = unsafe { sl_ptr.cast::<CScopeSlot>().offset_from(p.s) } as usize;
                        want[idx] = true;
                    }
                }
            }
        }
    }
    Ok(Some(want))
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn members_cubes_try_em_or_route(
    p_ptr: *mut c_void,
    members: *const i64,
    n: u32,
    span: CSiftScopeSpan,
    out_ptr: *mut c_void,
    has: *mut bool,
    handled_out: *mut bool,
    ws_out: &mut Vec<bool>,
    has_ws_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *handled_out = false;
        *has_ws_out = false;
    }
    if n > F2B_BM {
        return unsafe {
            sift_pg_invariant_fail(c"scope entity: batch exceeds limit".as_ptr(), err)
        };
    }
    if n == 0 {
        unsafe { *handled_out = true };
        return SiftStatus::Ok;
    }
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let out = out_ptr.cast::<SiftScopeCubeAccC>();
    let mems = unsafe { slice::from_raw_parts(members, n as usize) };
    if !p.any_dirty
        && !p.meta.is_null()
        && (unsafe { (*p.meta).hdr.flags } & SIFT_SMETA_ENTITY_MONTH) != 0
        && unsafe { (*p.meta).entity_month.len } > 0
        && !unsafe { sift_pg_store_is_table(p.store) }
        && sc.shape.ndims == 0
        && sc.shape.nrollups == 0
        && sc.shape.ndsets == 0
    {
        let (mut m0, mut m1) = (i32::MIN, i32::MAX);
        let ok = if span.all {
            true
        } else {
            m0 = scope_month_of(span.lo);
            m1 = span_last_month(&span);
            span_holds_months(&span, m0, m1)
        };
        if ok {
            let ie = p.excl_leaf < 0;
            for (i, &mem) in mems.iter().enumerate() {
                let dst = unsafe { out.add(i) };
                let rs = unsafe { sift_rs_f2a_scube_init(dst, sc.shape, err) };
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let mut got = false;
                let rs = unsafe {
                    sift_rs_f2a_scope_entity_month_cube(
                        p.meta, mem, m0, m1, true, ie, sc.shape, dst, &mut got, err,
                    )
                };
                if rs != SiftStatus::Ok {
                    return rs;
                }
                unsafe { *has.add(i) = got };
                if !got {
                    unsafe { sift_scube_free(dst) };
                }
            }
            unsafe { *handled_out = true };
            return SiftStatus::Ok;
        }
    }
    match unsafe { route_want_slots(p_ptr, mems, err) } {
        Ok(Some(v)) => {
            *ws_out = v;
            unsafe { *has_ws_out = true };
            SiftStatus::Ok
        }
        Ok(None) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_span_rows_decode_time(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    g: u32,
    r_ptr: *const c_void,
    sp_out: *mut CSiftScopeSpan,
    tn: *mut u32,
    tm: *mut *const i64,
    tnl: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut t: SiftScopeRowsFullC = unsafe { core::mem::zeroed() };
    let rs = unsafe {
        sift_pg_decode_cols(
            p_ptr,
            s_ptr,
            g,
            ptr::null(),
            0,
            SIFT_F2S_NEED_TIME,
            (&raw mut t).cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let r = unsafe { &*r_ptr.cast::<SiftScopeRowsFullC>() };
    unsafe {
        *sp_out = *(r.span.cast::<CSiftScopeSpan>());
        *tn = t.n;
        *tm = t.time;
        *tnl = t.time_null;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_span_rows_decode_rest(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    g: u32,
    r_ptr: *mut c_void,
    at: *const u16,
    n: u32,
    time: *mut i64,
    time_null: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &mut *r_ptr.cast::<SiftScopeRowsFullC>() };
    r.n = 0;
    if n > 0 {
        let rs = unsafe {
            sift_pg_decode_cols(
                p_ptr,
                s_ptr,
                g,
                at,
                n,
                SIFT_F2S_NEED_ALL & !SIFT_F2S_NEED_TIME,
                r_ptr,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        r.time = time;
        r.time_null = time_null;
    }
    SiftStatus::Ok
}
