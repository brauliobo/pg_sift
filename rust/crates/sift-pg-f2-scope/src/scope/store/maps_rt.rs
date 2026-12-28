use super::caches::CSiftScopeSpan;
use super::map_cells::{CMapDispatch, CSiftGranuleDict, CSiftScopeMapMeasure, CSiftStrCell};
use super::mm_rt::map_phys_of;
use super::pg_leaf::{sift_host_pg_mcxt_delete, sift_pg_invariant_fail, sift_pg_mcxt_switch};
use super::query_rt::sift_pg_over_slot_of;
use super::structs::{CScopeParts, CScopeSlot};
use crate::abi::consts::{SIFT_ENC_MASK, SIFT_ENC_PART_DICT};
use crate::f2::consts::{SIFT_CENC_DICT_CODE, SIFT_SMETA_ENTITY_MONTH};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeRowsFullC,
    sift_f2a_scope_node_at,
};
use crate::f2::cube::cube::{sift_rs_f2a_scube_init, sift_scube_free};
use crate::f2::cube::ent_month_read::{
    SiftRsF2aScopeEntityMonthCubeArgs, sift_rs_f2a_scope_entity_month_cube,
};
use crate::f2::cube::object::{
    sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_node_hits_any, sift_rs_f2a_scope_node_refs,
};
use crate::f2::cube::route::{
    sift_rs_f2a_scope_ent_route, sift_rs_f2a_scope_ent_route_gen, sift_rs_f2a_scope_member_keys,
};
use crate::f2::scope::common::SIFT_SCOPE_L1_CAP;
use crate::scope::store::cfg::structs::{
    CChunkRef, CF2Store, CGranuleView, CRowBuf, CScopeCfgFull, CScopeMapMeasures,
    SiftPgDecodeColsArgs, base_measures_of, sift_pg_decode_cols, sift_pg_granule_f8,
    sift_pg_granule_ints, sift_pg_granule_str_codes, sift_pg_granule_strs, sift_pg_rowbuf_is_group,
    sift_pg_slot_phys_direct, sift_pg_store_is_table,
};
use crate::scope::store::delta::rt::sift_pg_over_slot_part;
use crate::scope::store::over::core::{CSiftMeasMask, span_has};
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::shape::{scope_month_end, scope_month_first, scope_month_of};
use sift_pg_base::zero::FromZeros;
const F2B_BM: u32 = 256;
use crate::f2::consts::{SIFT_F2S_NEED_TIME, SIFT_ROUTE_NONE};
use crate::f2::scope::common::SIFT_F2S_NEED_ALL;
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
pub(crate) use crate::f2::scope::store::list::decode_rt::scale_time;
#[inline]
fn tag_exact(t: u8) -> bool {
    t == 0 || t == SIFT_COLTAG_JNULL
}
#[inline]
fn tag_clean(rb: &CRowBuf, lf: usize, i: usize) -> bool {
    unsafe {
        if rb.tag.is_null() {
            return true;
        }
        let col = *rb.tag.add(lf);
        col.is_null() || { *col.add(i) } == 0
    }
}
unsafe fn maps_have_key(
    maps: &CScopeMapMeasures,
    val_leaf: u16,
    s: *const c_char,
    len: u32,
) -> bool {
    unsafe {
        if len == 0 || s.is_null() {
            return false;
        }
        let needle = slice::from_raw_parts(s.cast::<u8>(), len as usize);
        for i in 0..usize::from(maps.n) {
            let m = &maps.entry[i];
            if m.val_leaf == val_leaf {
                let klen = CStr::from_ptr(m.key.as_ptr().cast()).to_bytes();
                if klen == needle {
                    return true;
                }
            }
        }
        false
    }
}
/* ---- 1. map_rows hooks ---- */
pub(crate) struct SiftF2bHookMapRowsMetaArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub(crate) p: &'a0 CScopeParts,
    pub(crate) r_ptr: *const SiftScopeRowsFullC,
    pub(crate) nm: &'a1 mut i32,
    pub(crate) ent: &'a2 mut *const CSiftScopeMapMeasure,
    pub(crate) fm: &'a3 mut CSiftMeasMask,
    pub(crate) rn: &'a4 mut u32,
    pub(crate) bm: &'a5 mut i32,
    pub(crate) pm: &'a6 mut CSiftMeasMask,
    pub(crate) tl: &'a7 mut i32,
    pub(crate) tu: &'a8 mut i64,
}
pub(crate) unsafe fn sift_f2b_hook_map_rows_meta(
    SiftF2bHookMapRowsMetaArgs {
        p,
        r_ptr,
        nm,
        ent,
        fm,
        rn,
        bm,
        pm,
        tl,
        tu,
    }: SiftF2bHookMapRowsMetaArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        let sc = &*p.sc.cast::<CScopeCfgFull>();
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
        *rn = if r_ptr.is_null() { 0 } else { (*r_ptr).n };
        *bm = base_measures_of(sc);
        *pm = p.map_meas;
        *tl = sc.time_leaf;
        *tu = sc.time_unit;
    }
}
pub(crate) struct SiftF2bHookMapParentPhysArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) p_ptr: *mut crate::scope::store::structs::CScopeParts,
    pub(crate) s_ptr: *mut c_void,
    pub(crate) m_ptr: *const CSiftScopeMapMeasure,
    pub(crate) v_ptr: *const CGranuleView,
    pub(crate) par_out: &'a0 mut i32,
    pub(crate) g_out: &'a1 mut i32,
    pub(crate) k_out: &'a2 mut i32,
    pub(crate) val_out: &'a3 mut i32,
    pub(crate) pd_out: &'a4 mut bool,
    pub(crate) hp_out: &'a5 mut bool,
    pub(crate) err: &'a6 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_map_parent_phys(
    SiftF2bHookMapParentPhysArgs {
        p_ptr,
        s_ptr,
        m_ptr,
        v_ptr,
        par_out,
        g_out,
        k_out,
        val_out,
        pd_out,
        hp_out,
        err,
    }: SiftF2bHookMapParentPhysArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let p = &*p_ptr;
        let (st, m) = (&*p.store.cast::<CF2Store>(), &*m_ptr);
        let par = i32::from((*(*st.schema).cols.add(usize::from(m.val_leaf))).parent);
        *par_out = par;
        match map_phys_of(p_ptr, s_ptr, m, err) {
            Ok(Some((g, k, v))) => {
                let gv = &*v_ptr;
                let chunks = gv.hdr.add(1).cast::<CChunkRef>();
                let enc = (*chunks.add((k + 1) as usize)).enc;
                *g_out = g;
                *k_out = k;
                *val_out = v;
                *hp_out = true;
                *pd_out = (enc & (SIFT_ENC_MASK | SIFT_ENC_PART_DICT))
                    == (SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT);
                SiftStatus::Ok
            }
            Ok(None) => {
                *g_out = -1;
                *k_out = -1;
                *val_out = -1;
                *hp_out = false;
                *pd_out = false;
                SiftStatus::Ok
            }
            Err(e) => e,
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_rows_set_meas(
    r_ptr: *mut SiftScopeRowsFullC,
    slot: u16,
    out: *mut i64,
    nulls: *mut u8,
) {
    let r = unsafe { &mut *r_ptr };
    r.meas[usize::from(slot)] = out;
    r.meas_null[usize::from(slot)] = nulls;
}
pub(crate) struct SiftF2bHookMapDecodeGroupPrepArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
> {
    pub(crate) _p_ptr: *mut crate::scope::store::structs::CScopeParts,
    pub(crate) s_ptr: *mut CScopeSlot,
    pub(crate) v_ptr: *const CGranuleView,
    pub(crate) parent: i32,
    pub(crate) key: i32,
    pub(crate) eoff_o: &'a0 mut *mut u32,
    pub(crate) ne_o: &'a1 mut u32,
    pub(crate) hc: &'a2 mut bool,
    pub(crate) ipd: &'a3 mut bool,
    pub(crate) code_o: &'a4 mut *mut u32,
    pub(crate) kn_o: &'a5 mut *mut bool,
    pub(crate) keys_o: &'a6 mut *mut CSiftStrCell,
    pub(crate) gd: &'a7 mut CSiftGranuleDict,
    pub(crate) pd: &'a8 mut *const CMapDispatch,
    pub(crate) err: &'a9 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_map_decode_group_prep(
    SiftF2bHookMapDecodeGroupPrepArgs {
        _p_ptr,
        s_ptr,
        v_ptr,
        parent,
        key,
        eoff_o,
        ne_o,
        hc,
        ipd,
        code_o,
        kn_o,
        keys_o,
        gd,
        pd,
        err,
    }: SiftF2bHookMapDecodeGroupPrepArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let v = &*v_ptr;
        let nr = usize::from((*v.hdr).nrows);
        let mut len = vec![0i64; nr.max(1)];
        let mut lnl = vec![false; nr.max(1)];
        let eoff = (crate::f2::scope::store::common::host_alloc_cur(
            (nr + 1) * size_of::<u32>(),
            false,
            err,
        ))
        .cast::<u32>();
        if eoff.is_null() {
            return SiftStatus::ErrOom;
        }
        crate::try_status!(sift_pg_granule_ints(
            v,
            parent,
            len.as_mut_ptr(),
            lnl.as_mut_ptr(),
            err
        ));
        let mut acc = 0u32;
        *eoff = 0;
        for row in 0..nr {
            acc += if lnl[row] { 0 } else { len[row] as u32 };
            *eoff.add(row + 1) = acc;
        }
        *eoff_o = eoff;
        *ne_o = acc;
        *hc = false;
        *ipd = false;
        *code_o = ptr::null_mut();
        *kn_o = ptr::null_mut();
        *keys_o = ptr::null_mut();
        *pd = (*s_ptr).map_codes.cast();
        if acc > 0 {
            {
                let code = crate::f2::scope::store::common::host_alloc_cur(
                    (acc as usize) * size_of::<u32>(),
                    false,
                    err,
                )
                .cast::<u32>();
                let kn = crate::f2::scope::store::common::host_alloc_cur(acc as usize, false, err)
                    .cast::<bool>();
                if code.is_null() || kn.is_null() {
                    return SiftStatus::ErrOom;
                }
                let mut got = false;
                crate::try_status!(sift_pg_granule_str_codes(
                    v, key, code, kn, gd, &mut got, err
                ));
                if !got {
                    let nbytes = (acc as usize) * size_of::<CSiftStrCell>();
                    let raw = crate::f2::scope::store::common::host_alloc_cur(nbytes, false, err);
                    let keys = raw.cast::<CSiftStrCell>();
                    if keys.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    crate::try_status!(sift_pg_granule_strs(v, key, keys, err));
                    *keys_o = keys;
                } else {
                    *hc = true;
                    *ipd = (*gd).part;
                    *code_o = code;
                    *kn_o = kn;
                }
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_map_decode_val_col(
    v: *const c_void,
    vc: i32,
    flt: bool,
    vals: *mut i64,
    nl: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if flt {
            sift_pg_granule_f8(v.cast(), vc, vals.cast(), nl, err)
        } else {
            sift_pg_granule_ints(v.cast(), vc, vals, nl, err)
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_map_slab_check_exact(
    p_ptr: *const CScopeParts,
    rb_ptr: *const c_void,
    m_ptr: *const CSiftScopeMapMeasure,
    span_ptr: *const CSiftScopeSpan,
) -> bool {
    unsafe {
        let p = &*p_ptr;
        let (st, sc, rb, m, span) = (
            &*p.store.cast::<CF2Store>(),
            &*p.sc.cast::<CScopeCfgFull>(),
            &*rb_ptr.cast::<CRowBuf>(),
            &*m_ptr,
            &*span_ptr,
        );
        let par = i32::from((*(*st.schema).cols.add(usize::from(m.val_leaf))).parent);
        let tl = sc.time_leaf;
        if !sift_pg_rowbuf_is_group(rb_ptr, par) {
            return false;
        }
        let (par_u, kl_u) = (par as usize, usize::from(m.key_leaf));
        let vl_u = usize::from(m.val_leaf);
        for r in 0..rb.n.max(0) as usize {
            if !span.all && tl >= 0 {
                let t_nl = *(*rb.isnull.add(tl as usize)).add(r);
                let t_v = scale_time(*(*rb.i.add(tl as usize)).add(r), sc.time_unit);
                if t_nl || !span_has(span, t_v, false) {
                    continue;
                }
            }
            if !tag_exact(*(*rb.tag.add(par_u)).add(r)) {
                return false;
            }
            let e0 = (*(*rb.estart.add(par_u)).add(r)) as usize;
            let e1 = (*(*rb.estart.add(par_u)).add(r + 1)) as usize;
            for e in e0..e1 {
                if !tag_exact(*(*rb.tag.add(kl_u)).add(e))
                    || !tag_exact(*(*rb.tag.add(vl_u)).add(e))
                {
                    return false;
                }
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_f2b_hook_map_slab_check_complete(
    p_ptr: *const CScopeParts,
    rb_ptr: *const c_void,
    span_ptr: *const CSiftScopeSpan,
) -> bool {
    unsafe {
        let p = &*p_ptr;
        let (st, sc, rb, span) = (
            &*p.store.cast::<CF2Store>(),
            &*p.sc.cast::<CScopeCfgFull>(),
            &*rb_ptr.cast::<CRowBuf>(),
            &*span_ptr,
        );
        if sc.map_meas.is_null() {
            return true;
        }
        let (maps, tl) = (&*sc.map_meas, sc.time_leaf);
        for i in 0..usize::from(maps.n) {
            let m = &maps.entry[i];
            if !p.map_meas.test(u32::from(m.slot)) {
                continue;
            }
            let first = (0..i).all(|j| {
                !p.map_meas.test(u32::from(maps.entry[j].slot))
                    || maps.entry[j].val_leaf != m.val_leaf
            });
            if !first {
                continue;
            }
            let par = i32::from((*(*st.schema).cols.add(usize::from(m.val_leaf))).parent);
            if m.complete == 0 || !sift_pg_rowbuf_is_group(rb_ptr, par) {
                return false;
            }
            let (par_u, kl_u) = (par as usize, usize::from(m.key_leaf));
            let vl_u = usize::from(m.val_leaf);
            for r in 0..rb.n.max(0) as usize {
                if !span.all && tl >= 0 {
                    let t_nl = *(*rb.isnull.add(tl as usize)).add(r);
                    let t_v = scale_time(*(*rb.i.add(tl as usize)).add(r), sc.time_unit);
                    if t_nl || !span_has(span, t_v, false) {
                        continue;
                    }
                }
                if !tag_clean(rb, par_u, r) {
                    return false;
                }
                let e0 = (*(*rb.estart.add(par_u)).add(r)) as usize;
                let e1 = (*(*rb.estart.add(par_u)).add(r + 1)) as usize;
                for e in e0..e1 {
                    if !tag_clean(rb, kl_u, e)
                        || !tag_clean(rb, vl_u, e)
                        || *(*rb.isnull.add(kl_u)).add(e)
                        || *(*rb.isnull.add(vl_u)).add(e)
                        || !maps_have_key(
                            maps,
                            m.val_leaf,
                            *(*rb.s.add(kl_u)).add(e),
                            *(*rb.slen.add(kl_u)).add(e),
                        )
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_f2b_hook_map_slab_eval(
    p_ptr: *const CScopeParts,
    rb_ptr: *const CRowBuf,
    row: i32,
    m_slot: i32,
    value: *mut i64,
    isnull: *mut u8,
) {
    unsafe {
        let p = &*p_ptr;
        let (st, sc, rb) = (
            &*p.store.cast::<CF2Store>(),
            &*p.sc.cast::<CScopeCfgFull>(),
            &*rb_ptr,
        );
        let idx = (m_slot - base_measures_of(sc)) as usize;
        let map = &(*sc.map_meas).entry[idx];
        let par = i32::from((*(*st.schema).cols.add(usize::from(map.val_leaf))).parent) as usize;
        let (kl_u, vl_u) = (usize::from(map.key_leaf), usize::from(map.val_leaf));
        let kbytes = CStr::from_ptr(map.key.as_ptr().cast()).to_bytes();
        *value = 0;
        *isnull = 1;
        if kbytes.is_empty() {
            return;
        }
        let e0 = (*(*rb.estart.add(par)).add(row as usize)) as usize;
        let e1 = (*(*rb.estart.add(par)).add((row + 1) as usize)) as usize;
        for e in e0..e1 {
            if *(*rb.isnull.add(kl_u)).add(e) {
                continue;
            }
            let slen = (*(*rb.slen.add(kl_u)).add(e)) as usize;
            if slen == kbytes.len() {
                let sp = *(*rb.s.add(kl_u)).add(e);
                let cur = slice::from_raw_parts(sp.cast::<u8>(), slen);
                if cur == kbytes {
                    if *(*rb.isnull.add(vl_u)).add(e) {
                        return;
                    }
                    let is_flt = (sc.shape.float_meas.w[(m_slot as usize) >> 6]
                        & (1u64 << ((m_slot as usize) & 63)))
                        != 0;
                    if is_flt {
                        *value = (*(*rb.f.add(vl_u)).add(e)).to_bits() as i64;
                    } else {
                        *value = *(*rb.i.add(vl_u)).add(e);
                    }
                    *isnull = 0;
                    return;
                }
            }
        }
    }
}
/* ---- 3. ent_batch hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_member_mask_run(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    members: *const i64,
    n: u32,
    first: u32,
    ng: u32,
    keep: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &*p_ptr;
        let (mut s_ptr, mut local) = (ptr::null_mut(), 0u32);
        crate::try_status!(sift_pg_over_slot_of(
            p_ptr, first, &mut s_ptr, &mut local, err
        ));
        let (member_leaf, mut leaf) = ((*p.sc).member_leaf, -1i32);
        let rs = sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), member_leaf, false, &mut leaf, err);
        sift_pg_base::try_status!(rs);
        if leaf < 0 {
            ptr::write_bytes(keep, 1, ng as usize);
            return SiftStatus::Ok;
        }
        let (cx, old) =
            match super::pg_leaf::enter_temp_mcxt(c"sift scope member filter".as_ptr(), err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        let mut part = ptr::null_mut();
        let mut rs = sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part, err);
        if rs == SiftStatus::Ok {
            rs = super::members_scan_rt::member_mask_probe_rust(
                super::members_scan_rt::MemberMaskProbeRustArgs {
                    p_ptr: &*p_ptr,
                    part,
                    leaf,
                    local,
                    ng,
                    members,
                    n,
                    keep,
                    err,
                },
            );
        }
        let _ = sift_pg_mcxt_switch(old.cast());
        let _ = sift_host_pg_mcxt_delete(cx.cast(), err);
        rs
    }
}
unsafe fn route_want_slots(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    members: &[i64],
    err: &mut SiftErrBuf,
) -> Result<Option<Vec<bool>>, SiftStatus> {
    unsafe {
        let p = &*p_ptr;
        if p.meta.is_null() || p.n == 0 {
            return Ok(None);
        }
        let m = &*p.meta;
        let (mut rgen, mut use_er) = (0u64, false);
        if m.ent_route.len > 0 {
            let rs = sift_rs_f2a_scope_ent_route_gen(p.meta.cast(), &mut rgen, &mut use_er, err);
            rs.into_result()?;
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
                crate::check_status(sift_rs_f2a_scope_ent_route(
                    p.meta.cast(),
                    mem,
                    homes.as_mut_ptr(),
                    64,
                    &mut nh,
                    &mut rk,
                    err,
                ))?;
                if rk == SIFT_ROUTE_NONE {
                    continue;
                }
                if nh > 64 {
                    return Ok(None);
                }
            } else {
                crate::check_status(sift_rs_f2a_scope_member_keys(
                    p.meta.cast(),
                    mem,
                    homes.as_mut_ptr(),
                    64,
                    &mut nh,
                    err,
                ))?;
                if nh == 0 || nh > 64 {
                    return Ok(None);
                }
            }
            all.extend_from_slice(&homes[..nh as usize]);
        }
        let mut want = vec![false; p.n as usize];
        let mg = if use_er { rgen } else { m.hdr.max_part_gen };
        for i in 0..(p.n as usize) {
            if (*p.s.add(i)).part_gen > mg {
                want[i] = true;
            }
        }
        if !all.is_empty() {
            let mut sm = members.to_vec();
            sm.sort_unstable();
            all.sort_unstable();
            all.dedup();
            let mut refs = [<SiftScopeGranRefC as FromZeros>::new_zeroed(); SIFT_SCOPE_L1_CAP];
            for &hk in &all {
                let (mut sc_buf, mut r_ptr) = (SiftScopeL2RootC::default(), ptr::null());
                crate::check_status(sift_rs_f2a_scope_l2_find_ord(
                    &*p.meta,
                    hk,
                    &mut sc_buf,
                    ptr::null_mut(),
                    &mut r_ptr,
                    err,
                ))?;
                if r_ptr.is_null() {
                    return Ok(None);
                }
                let r = &*r_ptr;
                for ni in 0..r.l1_count {
                    let mut nd_buf = SiftScopeL1NodeC::default();
                    crate::check_status(sift_f2a_scope_node_at(
                        p.meta,
                        r.l1_first + ni,
                        &mut nd_buf,
                        err,
                    ))?;
                    let nd_ptr = &raw const nd_buf;
                    let mut hits = false;
                    crate::check_status(sift_rs_f2a_scope_node_hits_any(
                        p.meta,
                        nd_ptr,
                        &sm,
                        sm.len() as u32,
                        &mut hits,
                        err,
                    ))?;
                    if !hits {
                        continue;
                    }
                    let mut nr = 0u32;
                    crate::check_status(sift_rs_f2a_scope_node_refs(
                        p.meta,
                        nd_ptr,
                        refs.as_mut_ptr(),
                        &mut nr,
                        err,
                    ))?;
                    for rf in refs.iter().take(nr as usize) {
                        let (mut sl_ptr, mut lg) = (ptr::null_mut(), 0u32);
                        crate::check_status(sift_pg_over_slot_of(
                            p_ptr,
                            rf.global_granule_idx,
                            &mut sl_ptr,
                            &mut lg,
                            err,
                        ))?;
                        if !sl_ptr.is_null() {
                            let idx = (sl_ptr.cast::<CScopeSlot>().offset_from(p.s)) as usize;
                            want[idx] = true;
                        }
                    }
                }
            }
        }
        Ok(Some(want))
    }
}
pub(crate) struct MembersCubesTryEmOrRouteArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) p_ptr: *mut crate::scope::store::structs::CScopeParts,
    pub(crate) members: *const i64,
    pub(crate) n: u32,
    pub(crate) span: CSiftScopeSpan,
    pub(crate) out_ptr: *mut SiftScopeCubeAccC,
    pub(crate) has: *mut bool,
    pub(crate) handled_out: &'a0 mut bool,
    pub(crate) ws_out: &'a1 mut Vec<bool>,
    pub(crate) has_ws_out: &'a2 mut bool,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn members_cubes_try_em_or_route(
    MembersCubesTryEmOrRouteArgs {
        p_ptr,
        members,
        n,
        span,
        out_ptr,
        has,
        handled_out,
        ws_out,
        has_ws_out,
        err,
    }: MembersCubesTryEmOrRouteArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *handled_out = false;
        *has_ws_out = false;
        if n > F2B_BM {
            return sift_pg_invariant_fail(c"scope entity: batch exceeds limit".as_ptr(), err);
        }
        if n == 0 {
            *handled_out = true;
            return SiftStatus::Ok;
        }
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let out = out_ptr;
        let mems = slice::from_raw_parts(members, n as usize);
        if !p.any_dirty
            && !p.meta.is_null()
            && ((*p.meta).hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0
            && (*p.meta).entity_month.len > 0
            && !sift_pg_store_is_table(p.store)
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
                    let dst = out.add(i);
                    crate::try_status!(sift_rs_f2a_scube_init(dst, sc.shape, err));
                    let mut got = false;
                    crate::try_status!(sift_rs_f2a_scope_entity_month_cube(
                        SiftRsF2aScopeEntityMonthCubeArgs {
                            m: p.meta,
                            entity_id: mem,
                            month_lo: m0,
                            month_hi: m1,
                            include_live: true,
                            include_excl: ie,
                            _shape: sc.shape,
                            out: dst,
                            ok_out: &mut got,
                            err
                        }
                    ));
                    *has.add(i) = got;
                    if !got {
                        sift_scube_free(dst);
                    }
                }
                *handled_out = true;
                return SiftStatus::Ok;
            }
        }
        match route_want_slots(p_ptr, mems, err) {
            Ok(Some(v)) => {
                *ws_out = v;
                *has_ws_out = true;
                SiftStatus::Ok
            }
            Ok(None) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
pub(crate) struct SiftF2bHookSpanRowsDecodeTimeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) p_ptr: *mut c_void,
    pub(crate) s_ptr: *mut c_void,
    pub(crate) g: u32,
    pub(crate) r_ptr: *const SiftScopeRowsFullC,
    pub(crate) sp_out: &'a0 mut CSiftScopeSpan,
    pub(crate) tn: &'a1 mut u32,
    pub(crate) tm: &'a2 mut *const i64,
    pub(crate) tnl: &'a3 mut *const u8,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_span_rows_decode_time(
    SiftF2bHookSpanRowsDecodeTimeArgs {
        p_ptr,
        s_ptr,
        g,
        r_ptr,
        sp_out,
        tn,
        tm,
        tnl,
        err,
    }: SiftF2bHookSpanRowsDecodeTimeArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut t = SiftScopeRowsFullC::default();
        crate::try_status!(sift_pg_decode_cols(SiftPgDecodeColsArgs {
            p: p_ptr,
            s: s_ptr,
            g,
            at: ptr::null(),
            n: 0,
            need: SIFT_F2S_NEED_TIME,
            r: (&raw mut t).cast(),
            err
        }));
        let r = &*r_ptr;
        *sp_out = *(r.span.cast::<CSiftScopeSpan>());
        *tn = t.n;
        *tm = t.time;
        *tnl = t.time_null;
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookSpanRowsDecodeRestArgs<'a0> {
    pub(crate) p_ptr: *mut c_void,
    pub(crate) s_ptr: *mut c_void,
    pub(crate) g: u32,
    pub(crate) r_ptr: *mut c_void,
    pub(crate) at: *const u16,
    pub(crate) n: u32,
    pub(crate) time: *mut i64,
    pub(crate) time_null: *mut u8,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_span_rows_decode_rest(
    SiftF2bHookSpanRowsDecodeRestArgs {
        p_ptr,
        s_ptr,
        g,
        r_ptr,
        at,
        n,
        time,
        time_null,
        err,
    }: SiftF2bHookSpanRowsDecodeRestArgs<'_>,
) -> SiftStatus {
    unsafe {
        let r = &mut *r_ptr.cast::<SiftScopeRowsFullC>();
        r.n = 0;
        if n > 0 {
            crate::try_status!(sift_pg_decode_cols(SiftPgDecodeColsArgs {
                p: p_ptr,
                s: s_ptr,
                g,
                at,
                n,
                need: SIFT_F2S_NEED_ALL & !SIFT_F2S_NEED_TIME,
                r: r_ptr,
                err
            }));
            r.time = time;
            r.time_null = time_null;
        }
        SiftStatus::Ok
    }
}
