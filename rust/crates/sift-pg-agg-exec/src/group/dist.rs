use crate::abi::agg::{CAggAcc, CSiftKeyDict};
use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::SVEC_DICT32;
use crate::common::{agg_class_of_oid, agg_col_class, agg_kind_distinct, vec_int_at, vec_is_valid};
use crate::consts::{
    SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT_DISTINCT,
    SAGG_SUM_DISTINCT,
};
pub use crate::distinct::dict_seen::sift_dictseen_fits;
pub use crate::distinct::key::{sift_dkey_free, sift_dkey_init};
use crate::group::abi::{CAggDictSlot, CAggFusedGroup, CAggSet, CSiftAggGroup};
use crate::group::dist_tiered::{
    DIST_PHASE_FINISHED, group_dist_live_bytes, sift_rs_group_dist_fused_init,
};
use crate::shared::exec_abi_vec::CSiftVec;
pub use GroupDictSrc as CSiftDictSrc;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::VEC_LEN;
/// C-ABI mirror of `SiftDictSrc` (`src/agg/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct GroupDictSrc {
    pub r#gen: u64,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const u8,
}
/// Wire header of a grouped generic distinct key `(plen, nulls, hash)`.
#[repr(C, packed)]
#[derive(Copy, Clone)]
struct DistKeyHdr {
    plen: u32,
    nulls: u64,
    hash: u64,
}
pub type AggDistKeyFn = unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32);
pub use crate::leaf::{
    sift_distinct_bytes, sift_distinct_count, sift_distinct_free, sift_distinct_reset,
    sift_distinct_set_budget, sift_distinct_stats, sift_r3_dist_add_dkey, sift_r3_dist_add_raw,
    sift_r3_dist_add_u64, sift_r3_dist_dict_batch, sift_r3_dist_dict_create,
    sift_r3_dist_dict_exact, sift_r3_dist_dict_part, sift_r3_dist_dict_rows,
    sift_r3_dist_finish_add_fn, sift_r3_dist_finish_d, sift_r3_dist_flat_add_u64,
    sift_r3_dist_flat_create, sift_r3_dist_flat_move, sift_r3_dist_fold_value_pg,
    sift_r3_dist_genkeys_is, sift_r3_dist_gflat_add_batch, sift_r3_dist_gflat_create,
    sift_r3_dist_gflat_move, sift_r3_dist_hash_budget, sift_r3_dist_plain_row,
    sift_r3_dist_row_to_dist_pg,
};
#[inline]
pub unsafe fn sift_du64_count(d: *const u8) -> u64 {
    unsafe { crate::pipe::pg_exec::sift_du64_count(d.cast()) }
}
#[inline]
pub unsafe fn sift_du64_free(d: *mut u8) {
    unsafe { crate::pipe::pg_exec::sift_du64_free(d.cast()) }
}
#[inline]
pub unsafe fn sift_dictseen_count(d: *const u8) -> u64 {
    unsafe { crate::vexpr::host::sift_dictseen_count(d.cast()) }
}
#[inline]
pub unsafe fn sift_dictseen_free(d: *mut u8) {
    unsafe { crate::vexpr::host::sift_dictseen_free(d.cast()) }
}
#[inline]
const fn agg_kind_valued(kind: u32) -> bool {
    kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT
}
#[inline]
pub fn dist_by_row(a: &CSiftAggCall) -> bool {
    let cls = agg_col_class(a.arg.typid, a.arg.scale);
    a.nxcols > 0 || !matches!(cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL) || agg_kind_valued(a.kind)
}
#[inline]
pub unsafe fn dist_valued(g: &CSiftAggGroup, slot: u32) -> bool {
    let w = slot >> 6;
    if w >= g.dvalued_words {
        return false;
    }
    unsafe { ((*g.dvalued.add(w as usize) >> (slot & 63)) & 1) != 0 }
}
pub unsafe fn dist_set_budget(g: *const CSiftAggGroup, set: *const CAggSet) -> u64 {
    unsafe {
        let (g_ref, dist) = (&*g, (*set).dstate.dist);
        let self_b = if !dist.is_null() {
            sift_distinct_bytes(dist.cast())
        } else {
            0
        };
        let live = group_dist_live_bytes(g.cast());
        let other = live.saturating_sub(self_b);
        let db = g_ref.dist_budget;
        let avail = db.saturating_sub(other);
        let grp_share = g_ref.budget.saturating_sub(db);
        let grp_excess = g_ref.tracked_group.saturating_sub(grp_share);
        let eb = g_ref.exec_budget;
        let room = if eb.is_null() || (*eb).total == u64::MAX {
            u64::MAX
        } else {
            let other_res = (*eb).reserved.saturating_sub(self_b + grp_excess);
            (*eb).total.saturating_sub(other_res)
        };
        let nsets = g_ref.nsets as u64;
        let share = if nsets <= 1 {
            db
        } else {
            avail.max((db / nsets).min(32 * 1024))
        };
        share.min(room).max(32 * 1024)
    }
}
pub unsafe fn sift_rs_group_dist_init(g: *mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g_ref = &mut *g;
        let spec = &*g_ref.spec;
        let naggs = spec.naggs.max(0) as usize;
        let aggs = opt_slice(spec.agg, naggs);
        let (dslot_p, dagg_p) = crate::group::dist_ops::alloc_i32_pair(naggs.max(1))?;
        g_ref.dslot = dslot_p;
        g_ref.dagg = dagg_p;
        let (dslot, dagg) = (opt_slice_mut(dslot_p, naggs), opt_slice_mut(dagg_p, naggs));
        let (mut k, mut has_valued) = (0usize, false);
        for (j, a) in aggs.iter().enumerate() {
            dslot[j] = -1;
            if agg_kind_distinct(a.kind) {
                dagg[k] = j as i32;
                has_valued |= agg_kind_valued(a.kind);
                dslot[j] = k as i32;
                k += 1;
            }
        }
        g_ref.ndist = k as i32;
        if has_valued {
            let words = k.div_ceil(64) as u32;
            let dv_p =
                crate::common::pg_alloc_bytes(ptr::null_mut(), (words as usize) * 8, 8, true)?
                    .cast::<u64>();
            g_ref.dvalued_words = words;
            g_ref.dvalued = dv_p;
            let dv = opt_slice_mut(dv_p, words as usize);
            for (i, &aj) in dagg[..k].iter().enumerate() {
                if agg_kind_valued(aggs[aj as usize].kind) {
                    dv[i >> 6] |= 1u64 << (i & 63);
                }
            }
        }
        let dist_only = naggs == 1 && aggs[0].kind == SAGG_COUNT_DISTINCT && !dist_by_row(&aggs[0]);
        g_ref.dist_only = dist_only;
        let hbudget = sift_r3_dist_hash_budget();
        g_ref.dist_budget = if k > 0 {
            if dist_only && g_ref.dist_put.is_none() {
                (g_ref.budget / 4 * 3).min(hbudget / 4 * 3)
            } else {
                (g_ref.budget / 2).min(hbudget / 2)
            }
        } else {
            0
        };
        sift_dkey_init(&raw mut g_ref.dkey, g_ref.cx);
        sift_dkey_init(&raw mut g_ref.pkey, g_ref.cx);
        sift_rs_group_dist_fused_init(g)
    }
}
pub(crate) unsafe fn group_dist_emit_mask(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    fg: *const CAggFusedGroup,
    prefix: *const u8,
    plen: u32,
    mut mask: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nk = (*set).nk;
        let state = if nk == 0 {
            (*set).plain.cast::<u8>()
        } else {
            let mut st_ptr = ptr::null_mut();
            let st = crate::leaf::dist::dist_group_state(set, prefix, plen, &mut st_ptr);
            st?;
            st_ptr
        };
        let (off, fg_ref) = ((*g).off, &*fg);
        while mask != 0 {
            let arm = mask.trailing_zeros() as usize;
            let agg_j = fg_ref.aggs[arm] as usize;
            let acc = state.add(*off.add(agg_j) as usize).cast::<CAggAcc>();
            (*acc).v0 += 1;
            mask &= mask - 1;
        }
        if nk > 0 {
            return crate::leaf::dist::dist_spill_if_over(g);
        }
    }
    Ok(())
}
pub unsafe fn group_dist_key_hash(key: *const u8) -> u64 {
    unsafe { ptr::read_unaligned(key.cast::<DistKeyHdr>()).hash }
}
pub(crate) unsafe fn group_key_equal(
    set: *const CAggSet,
    a: &[u8],
    b: &[u8],
) -> Result<bool, sift_host::SiftError> {
    if a == b {
        return Ok(true);
    }
    unsafe {
        let Some(set) = set.as_ref() else {
            return Ok(false);
        };
        let g = &*set.owner;
        let ha = a.as_ptr().cast::<DistKeyHdr>().read_unaligned();
        let hb = b.as_ptr().cast::<DistKeyHdr>().read_unaligned();
        if ha.nulls != hb.nulls || a[ha.plen as usize + 4..] != b[hb.plen as usize + 4..] {
            return Ok(false);
        }
        let mut pa = a.as_ptr().add(size_of::<DistKeyHdr>());
        let mut pb = b.as_ptr().add(size_of::<DistKeyHdr>());
        for (i, &k) in set.kidx[..set.nk as usize].iter().enumerate() {
            if ha.nulls & (1 << i) != 0 {
                continue;
            }
            if sift_r3_dist_genkeys_is(g.gkeys, k) {
                if !crate::leaf::direct::try_pg(|| {
                    crate::host::sift_agg_genkeys_equal(
                        g.gkeys,
                        k,
                        (&raw mut pa).cast(),
                        (&raw mut pb).cast(),
                    )
                })? {
                    return Ok(false);
                }
                continue;
            }
            let typid = (*(*g.spec).key.add(k as usize)).typid;
            let len = if agg_class_of_oid(typid) == SAGG_C_TEXT {
                let len = pa.cast::<u32>().read_unaligned();
                if len != pb.cast::<u32>().read_unaligned() {
                    return Ok(false);
                }
                4 + len as usize
            } else {
                8
            };
            if crate::guard::opt_slice(pa, len) != crate::guard::opt_slice(pb, len) {
                return Ok(false);
            }
            pa = pa.add(len);
            pb = pb.add(len);
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_group_dist_dist_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<*mut u8, sift_host::SiftError> {
    unsafe { group_dist_dist_of(g, set) }
}
pub(crate) unsafe fn group_dist_dist_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<*mut u8, sift_host::SiftError> {
    unsafe {
        let set = &mut *set;
        let ds = &mut set.dstate;
        if !ds.dist.is_null() {
            return Ok(ds.dist.cast());
        }
        if ds.phase == DIST_PHASE_FINISHED {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::Invariant {
                    msg: "count distinct: a pair came after the counts reached the groups".into(),
                },
            ));
        }
        let budget = dist_set_budget(g, set);
        let mut d = ptr::null_mut();
        crate::leaf::dist::dist_create_for_set(g, set, budget, &mut d)?;
        set.dstate.dist = d;
        Ok(d.cast())
    }
}
pub unsafe fn flat_add(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    vals: *const u64,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g_r = &*g;
        let (cx, nd) = (g_r.cx, g_r.ndist as usize);
        let ds = &mut (*set).dstate;
        crate::group::dist_ops::ensure_dist_slot_pair(cx, &mut ds.flat, &mut ds.flat_moved, nd)?;
        let (flat_arr, moved_arr) = (ds.flat, ds.flat_moved);
        let mut done = 0u32;
        if !*moved_arr.add(slot as usize) {
            let fslot = flat_arr.add(slot as usize);
            if (*fslot).is_null() {
                sift_r3_dist_flat_create(
                    cx,
                    g_r.dist_budget / (g_r.nsets as u64 * nd as u64),
                    fslot,
                )?;
            }
            sift_r3_dist_flat_add_u64(*fslot, vals, n, &mut done)?;
            if done == n {
                return Ok(());
            }
            sift_r3_dist_flat_move(g, set, slot)?;
        }
        let d = group_dist_dist_of(g, set)?;
        for &v in &opt_slice(vals, n as usize)[done as usize..] {
            sift_r3_dist_add_u64(d.cast(), slot, v)?;
        }
    }
    Ok(())
}
pub unsafe fn dict_slot_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
) -> Result<*mut CAggDictSlot, sift_host::SiftError> {
    unsafe {
        let ds = &mut (*set).dstate;
        if ds.dict.is_null() {
            let (cx, nd) = ((*g).cx, (*g).ndist.max(0) as usize);
            let arr =
                crate::common::pg_alloc_bytes(cx, nd.max(1) * size_of::<CAggDictSlot>(), 8, true)?
                    .cast::<CAggDictSlot>();
            for (k, ent) in opt_slice_mut(arr, nd).iter_mut().enumerate() {
                ent.g = g;
                ent.set = set;
                ent.slot = k as u32;
            }
            ds.dict = arr;
        }
        Ok(ds.dict.add(slot as usize))
    }
}
unsafe fn dict_slot(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
) -> Result<*mut CAggDictSlot, sift_host::SiftError> {
    unsafe {
        let out = dict_slot_of(g, set, slot)?;
        let ent = &mut *out;
        if ent.seen.is_null() {
            let g_r = &*g;
            let base = if g_r.dist_put.is_none() {
                g_r.dist_budget / 2
            } else {
                sift_r3_dist_hash_budget()
            };
            let mut seen = ptr::null_mut();
            sift_r3_dist_dict_create(
                g_r.cx,
                base / (g_r.nsets as u64 * g_r.ndist as u64),
                &mut seen,
            )?;
            ent.seen = seen;
        }
        Ok(out)
    }
}
pub unsafe fn group_dist_dict_only(g: *const CSiftAggGroup) -> bool {
    unsafe {
        let g = &*g;
        let spec = &*g.spec;
        g.nsets == 1
            && (*g.set).nk == 0
            && g.nfilters == 0
            && spec.naggs != 0
            && opt_slice(spec.agg, spec.naggs.max(0) as usize)
                .iter()
                .all(|a| {
                    a.kind == SAGG_COUNT_DISTINCT
                        && a.nxcols == 0
                        && a.arg.derive == 0
                        && a.fclause == 0
                })
    }
}
pub unsafe fn group_dist_dict_fits(src: *const CSiftDictSrc) -> bool {
    unsafe { sift_dictseen_fits(src.cast()) }
}
pub unsafe fn sift_rs_group_dist_dict_part(
    g: *mut CSiftAggGroup,
    attno: i32,
    src: &CSiftDictSrc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = &*(*g).spec;
        let naggs = spec.naggs.max(0) as usize;
        let aggs = opt_slice(spec.agg, naggs);
        let dslot = opt_slice((*g).dslot, naggs);
        for (j, a) in aggs.iter().enumerate() {
            if a.arg.attno == attno {
                let ds = dict_slot(g, (*g).set, dslot[j] as u32)?;
                sift_r3_dist_dict_part(ds, src)?;
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_group_dist_dict_drain(
    g: *mut CSiftAggGroup,
    fn_cb: AggDistKeyFn,
    arg: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe { group_dist_dict_drain(g, fn_cb, arg) }
}
pub(crate) unsafe fn group_dist_dict_drain(
    g: *mut CSiftAggGroup,
    fn_cb: AggDistKeyFn,
    arg: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nd = (*g).ndist.max(0) as usize;
        let nsets = (*g).nsets.max(0) as usize;
        for s in 0..nsets {
            let set = (*g).set.add(s);
            if (*set).dstate.dict.is_null() {
                continue;
            }
            for k in 0..nd {
                let ent = (*set).dstate.dict.add(k);
                if !(*ent).seen.is_null() && !(*ent).direct {
                    crate::leaf::dist_rows::dist_dict_drain_one(ent, fn_cb, arg.cast())?;
                }
            }
        }
    }
    Ok(())
}
pub unsafe fn group_dist_dict_load(g: *const CSiftAggGroup) -> u64 {
    unsafe {
        let g = &*g;
        let nd = g.ndist.max(0) as usize;
        let mut n = 0u64;
        for set in opt_slice(g.set, g.nsets.max(0) as usize) {
            for ent in opt_slice(set.dstate.dict, nd) {
                if !ent.seen.is_null() {
                    n += sift_dictseen_count(ent.seen.cast_const().cast());
                }
            }
        }
        n
    }
}
pub unsafe fn sift_rs_group_dist_plain(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    n_raw: u16,
    take: *const u64,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g_r = &*g;
        let a = &*(*g_r.spec).agg.add(j as usize);
        let v = &**argvec.add(j as usize);
        let slot = *g_r.dslot.add(j as usize) as u32;
        let row_key = dist_by_row(a);
        let has_put = g_r.dist_put.is_some();
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                if !has_put && (*set).nk == 0 && !row_key {
                    let mut vals = [0u64; VEC_LEN];
                    let mut n = 0usize;
                    let _ =
                        crate::group::dist_ops::for_each_mask_bit(take, usize::from(n_raw), |r| {
                            if vec_is_valid(v, r) {
                                vals[n] = vec_int_at(v, r) as u64;
                                n += 1;
                            }
                            Ok(())
                        });
                    if n > 0 {
                        return flat_add(g, set, slot, vals.as_ptr(), n as u32);
                    }
                    return Ok(());
                }
                let d = if !has_put {
                    group_dist_dist_of(g, set)?
                } else {
                    ptr::null_mut()
                };
                let nxcols = a.nxcols;
                if v.r#type == SVEC_DICT32 && nxcols == 0 {
                    let ds = dict_slot(g, set, slot)?;
                    let kd = &*v.dict.cast::<CSiftKeyDict>();
                    let src = CSiftDictSrc {
                        r#gen: kd.gen_id,
                        n: kd.d.n,
                        off: kd.d.off,
                        bytes: kd.d.bytes.cast(),
                    };
                    let mut handled = false;
                    let valid_p = if v.all_valid { ptr::null() } else { v.valid };
                    sift_r3_dist_dict_batch(
                        ds,
                        &src,
                        v.data.cast(),
                        take,
                        valid_p,
                        n_raw,
                        &mut handled,
                    )?;
                    if handled {
                        return Ok(());
                    }
                }
                (*dict_slot_of(g, set, slot)?).mixed = true;
                crate::group::dist_ops::for_each_mask_bit(take, usize::from(n_raw), |r| {
                    if nxcols == 0 && !vec_is_valid(v, r) {
                        return Ok(());
                    }
                    if !has_put && !row_key {
                        return sift_r3_dist_add_u64(d.cast(), slot, vec_int_at(v, r) as u64);
                    }
                    sift_r3_dist_plain_row(g, set, j, slot, row_key, argvec, r as u16)
                })
            })(),
            err,
        )
    }
}
