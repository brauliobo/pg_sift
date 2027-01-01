use crate::abi::agg::CSiftKeyDict;
use crate::abi::spec::CSiftAggCall;
use crate::abi::svec_typed::SvecPtr;
use crate::common::{agg_col_class, agg_kind_distinct, vec_int_at, vec_is_valid};
use crate::consts::{SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT_DISTINCT, SAGG_SUM_DISTINCT};
pub use crate::distinct::dict_seen::CSiftDictSrc;
use crate::distinct::dict_seen::SiftRsDictSeen;
pub use crate::distinct::dict_seen::sift_dictseen_fits;
pub use crate::distinct::key::{sift_dkey_free, sift_dkey_init};
use crate::group::abi::{CAggFusedGroup, CAggSet, CSiftAggGroup, DictSlot};
use crate::group::dist_tiered::{DIST_PHASE_FINISHED, group_dist_live_bytes, sift_rs_group_dist_fused_init};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group::SetIndex;

use core::mem::size_of;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtOps;
use sift_vec::VEC_LEN;
/// Wire header of a grouped generic distinct key `(plen, nulls, hash)`.
#[repr(C, packed)]
#[derive(Copy, Clone)]
pub(crate) struct DistKeyHdr {
    pub(crate) plen: u32,
    pub(crate) nulls: u64,
    pub(crate) hash: u64,
}
pub use crate::leaf::{
    sift_r3_dist_dict_rows, sift_r3_dist_flat_move, sift_r3_dist_fold_value_pg, sift_r3_dist_gflat_move,
    sift_r3_dist_hash_budget, sift_r3_dist_plain_row, sift_r3_dist_row_to_dist_pg,
};
#[inline]
pub unsafe fn sift_du64_count(d: *const u8) -> u64 {
    unsafe { crate::pipe::pg_exec::sift_du64_count(&*d.cast()) }
}
#[inline]
pub unsafe fn sift_du64_free(d: *mut u8) {
    unsafe { crate::common::free_owned_handle(d.cast::<crate::pipe::pg_exec::CSiftDistinctU64>()) }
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
pub unsafe fn dist_set_budget(g_ref: &CSiftAggGroup, set: &CAggSet) -> u64 {
    unsafe {
        let self_b = set.dstate.dist.as_ref().map_or(0, |d| d.bytes());
        let live = group_dist_live_bytes(g_ref);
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
        let nsets = g_ref.nsets() as u64;
        let share = if nsets <= 1 { db } else { avail.max((db / nsets).min(32 * 1024)) };
        share.min(room).max(32 * 1024)
    }
}
pub unsafe fn sift_rs_group_dist_init(g: *mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g_ref = &mut *g;
        let spec = &*g_ref.spec;
        let naggs = spec.calls.len();
        let aggs = &spec.calls[..naggs];
        let (dslot_p, dagg_p) = crate::group::dist_ops::alloc_i32_pair(naggs.max(1))?;
        g_ref.dslot = dslot_p;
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
        g_ref.own_daggs(dagg_p, k as i32);
        if has_valued {
            let words = k.div_ceil(64) as u32;
            let dv_p = crate::common::pg_alloc_bytes(ptr::null_mut(), (words as usize) * 8, 8, true)?.cast::<u64>();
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
            crate::leaf::dist::dist_group_state(&mut *g, &mut *set, opt_slice(prefix, plen as usize))?.as_ptr()
        };
        let (off, fg_ref) = ((*g).off, &*fg);
        while mask != 0 {
            let arm = mask.trailing_zeros() as usize;
            let agg_j = fg_ref.aggs[arm] as usize;
            let acc = state.add(*off.add(agg_j) as usize).cast::<Acc>();
            (*acc).v0 += 1;
            mask &= mask - 1;
        }
        if nk > 0 {
            return crate::leaf::dist::dist_spill_if_over(&mut *g);
        }
    }
    Ok(())
}
pub unsafe fn group_dist_key_hash(key: *const u8) -> u64 {
    unsafe { ptr::read_unaligned(key.cast::<DistKeyHdr>()).hash }
}
pub(crate) unsafe fn group_dist_dist_of(
    g: &mut CSiftAggGroup,
    index: SetIndex,
) -> Result<&mut crate::leaf::dist::DistinctWrap, sift_host::SiftError> {
    unsafe {
        let set = g.set_ptr(index.ordinal() as usize);
        if let Some(d) = &mut (*set).dstate.dist {
            return Ok(d.get_mut());
        }
        if (*set).dstate.phase == DIST_PHASE_FINISHED {
            return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Invariant {
                msg: "count distinct: a pair came after the counts reached the groups".into(),
            }));
        }
        let budget = dist_set_budget(g, &*set);
        let d = crate::leaf::dist::dist_create_for_set(g, &*set, budget)?;
        Ok((*set).dstate.dist.insert(d).get_mut())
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
        let set_index = SetIndex::of(&*g, set);
        let g_r = &*g;
        let (cx, nd) = (g_r.cx, g_r.ndist() as usize);
        let ds = &mut (*set).dstate;
        crate::group::dist_ops::ensure_dist_slot_pair(cx, &mut ds.flat, &mut ds.flat_moved, nd)?;
        let (flat_arr, moved_arr) = (ds.flat, ds.flat_moved);
        let mut done = 0u32;
        if !*moved_arr.add(slot as usize) {
            let fslot = flat_arr.add(slot as usize);
            if (*fslot).is_null() {
                *fslot = crate::pipe::pg_exec::sift_du64_create(
                    sift_pg_base::pg::McxtRef::from_raw(cx),
                    g_r.dist_budget / (g_r.nsets() as u64 * nd as u64),
                )?
                .as_ptr()
                .cast();
            }
            done = crate::leaf::direct::try_pg(|| {
                crate::pipe::pg_exec::sift_du64_add(&mut *(*fslot).cast(), opt_slice(vals, n as usize))
            })?;
            if done == n {
                return Ok(());
            }
            sift_r3_dist_flat_move(&mut *g, set_index, slot)?;
        }
        let d = group_dist_dist_of(&mut *g, set_index)?;
        for &v in &opt_slice(vals, n as usize)[done as usize..] {
            d.add_key(slot, &v.to_ne_bytes())?;
        }
    }
    Ok(())
}
unsafe fn prepare_dict_key(key: &mut crate::group::abi::CSiftBytes, i: usize, bytes: &[u8]) -> Result<(), SiftError> {
    if i & 4095 == 0 {
        crate::abi::pg_leaves::check_interrupts()?;
    }
    crate::distinct::key::sift_dkey_reset(key);
    unsafe { crate::distinct::key::bytes(key, bytes.as_ptr().cast(), bytes.len() as u32) }
}

#[derive(Clone, Copy)]
pub(crate) struct DictIndex {
    pub(crate) set: SetIndex,
    pub(crate) slot: u32,
}
impl DictIndex {
    pub(crate) unsafe fn entry(self, g: &mut CSiftAggGroup) -> Result<&mut DictSlot, SiftError> {
        unsafe {
            let ds = &mut (*g.set_ptr(self.set.ordinal() as usize)).dstate;
            if ds.dict.is_null() {
                let nd = g.ndist().max(1) as usize;
                ds.dict = crate::common::pg_alloc_bytes(g.cx, nd * size_of::<DictSlot>(), 8, true)?.cast();
            }
            Ok(&mut *ds.dict.add(self.slot as usize))
        }
    }

    unsafe fn prepare(self, g: &mut CSiftAggGroup) -> Result<(), SiftError> {
        unsafe {
            if self.entry(g)?.seen.is_none() {
                let base = if g.dist_put.is_none() { g.dist_budget / 2 } else { sift_r3_dist_hash_budget() };
                let budget = base / (g.nsets() as u64 * g.ndist() as u64);
                let cx = sift_pg_base::pg::McxtRef::from_raw(g.cx);
                self.entry(g)?.seen = Some(crate::leaf::dist::DictCounter::new(cx, SiftRsDictSeen::new(budget))?);
            }
            Ok(())
        }
    }

    pub(crate) unsafe fn update<T>(
        self,
        g: &mut CSiftAggGroup,
        run: impl FnOnce(&mut SiftRsDictSeen) -> T,
    ) -> Result<T, SiftError> {
        unsafe {
            let entry = self.set.get(g).dstate.dict.add(self.slot as usize);
            let seen = (*entry).seen.as_mut().ok_or_else(|| SiftError::invariant("missing DISTINCT dictionary"))?;
            let result = run(seen.get_mut());
            for (i, bytes) in (*entry).seen.iter().flat_map(|d| d.get().pending()).enumerate() {
                prepare_dict_key(&mut g.dkey, i, bytes)?;
                (*entry).mixed = true;
                crate::leaf::dist::call_dist_put(
                    g,
                    self.set,
                    self.slot,
                    crate::guard::opt_slice(g.dkey.buf, g.dkey.len as usize),
                )?;
            }
            Ok(result)
        }
    }
}
pub unsafe fn group_dist_dict_only(g: *const CSiftAggGroup) -> bool {
    unsafe {
        let g = &*g;
        let spec = &*g.spec;
        g.nsets() == 1
            && (*g.set_ptr(0)).nk == 0
            && g.nfilters == 0
            && spec.calls.count() != 0
            && spec
                .calls
                .iter()
                .all(|a| a.kind == SAGG_COUNT_DISTINCT && a.nxcols == 0 && a.arg.derive == 0 && a.fclause == 0)
    }
}
pub unsafe fn group_dist_dict_fits(src: *const CSiftDictSrc) -> bool {
    unsafe { sift_dictseen_fits(src) }
}
pub unsafe fn sift_rs_group_dist_dict_part(
    g: *mut CSiftAggGroup,
    attno: i32,
    src: &CSiftDictSrc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = &*(*g).spec;
        let naggs = spec.calls.len();
        let aggs = &spec.calls[..naggs];
        let dslot = opt_slice((*g).dslot, naggs);
        for (j, a) in aggs.iter().enumerate() {
            if a.arg.attno == attno {
                let index = DictIndex { set: SetIndex::at(0), slot: dslot[j] as u32 };
                index.prepare(&mut *g)?;
                if let Some(src) = src.view() {
                    index.update(&mut *g, |d| d.part(&src))?;
                }
            }
        }
    }
    Ok(())
}
pub(crate) unsafe fn group_dist_dict_drain(
    g: *mut CSiftAggGroup,
    mut emit: impl FnMut(u32, u32, &[u8]) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nd = (*g).ndist().max(0) as usize;
        let nsets = (*g).nsets().max(0) as usize;
        for s in 0..nsets {
            let set = (*g).set_ptr(s);
            if (*set).dstate.dict.is_null() {
                continue;
            }
            for k in 0..nd {
                let entry = (*set).dstate.dict.add(k);
                if (*entry).direct {
                    continue;
                }
                let Some(seen) = (*entry).seen.as_mut() else { continue };
                seen.get_mut().drain();
                for (i, bytes) in (*entry).seen.iter().flat_map(|d| d.get().pending()).enumerate() {
                    let key = &mut (*g).dkey;
                    prepare_dict_key(key, i, bytes)?;
                    let (buf, len) = (key.buf, key.len);
                    emit(s as u32, k as u32, opt_slice(buf, len as usize))?;
                }
            }
        }
    }
    Ok(())
}
pub unsafe fn group_dist_dict_load(g: *const CSiftAggGroup) -> u64 {
    unsafe {
        let g = &*g;
        let nd = g.ndist().max(0) as usize;
        let mut n = 0u64;
        for set in g.sets() {
            for ent in opt_slice(set.dstate.dict, nd) {
                if let Some(seen) = &ent.seen {
                    n += seen.get().count();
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
        let set_index = SetIndex::of(&*g, set);
        let g_r = &*g;
        let a = &(&*g_r.spec).calls[j as usize];
        let slot = *g_r.dslot.add(j as usize) as u32;
        let row_key = dist_by_row(a);
        let has_put = g_r.dist_put.is_some();
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                let spec = &*g_r.spec;
                let at = j as usize;
                let width = if spec.calls[at].nxcols > 0 { spec.extra_vec(at + 1) } else { at + 1 };
                let input = crate::leaf::dist::DistinctInput::from_batch(
                    spec,
                    at,
                    crate::guard::opt_slice(argvec.cast(), width),
                    slot,
                )?;
                let v = input.first;
                let take_s = opt_slice(take, usize::from(n_raw).div_ceil(64));
                if !has_put && (*set).nk == 0 && !row_key {
                    let mut vals = [0u64; VEC_LEN];
                    let mut n = 0usize;
                    let _ = crate::group::dist_ops::for_each_mask_bit(take_s, usize::from(n_raw), |r| {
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
                let nxcols = a.nxcols;
                if let Some(SvecPtr::Dict32(codes)) = SvecPtr::from_vec(v)
                    && nxcols == 0
                {
                    let index = DictIndex { set: set_index, slot };
                    index.prepare(&mut *g)?;
                    let kd = &*v.dict_ptr().cast::<CSiftKeyDict>();
                    let src = CSiftDictSrc { r#gen: kd.gen_id, n: kd.d.n, off: kd.d.off, bytes: kd.d.bytes.cast() };
                    if let Some(src) = src.view() {
                        let codes = opt_slice(codes, usize::from(n_raw));
                        let valid = (!v.all_valid && !v.valid_mut_ptr().is_null() && n_raw != 0)
                            .then(|| opt_slice(v.valid_mut_ptr(), usize::from(n_raw).div_ceil(64)));
                        if index.update(&mut *g, |d| d.batch(&src, codes, take_s, valid))? {
                            return Ok(());
                        }
                    }
                }
                DictIndex { set: set_index, slot }.entry(&mut *g)?.mixed = true;
                let valid = |r| nxcols != 0 || vec_is_valid(v, r);
                if !has_put && !row_key {
                    let d = group_dist_dist_of(&mut *g, set_index)?;
                    return crate::group::dist_ops::for_each_mask_bit(take_s, usize::from(n_raw), |r| {
                        if valid(r) {
                            d.add_key(slot, &vec_int_at(v, r).to_ne_bytes())?;
                        }
                        Ok(())
                    });
                }
                crate::group::dist_ops::for_each_mask_bit(take_s, usize::from(n_raw), |r| {
                    if !valid(r) {
                        return Ok(());
                    }
                    sift_r3_dist_plain_row(&mut *g, set_index, input, row_key, r as u16)
                })
            })(),
            err,
        )
    }
}
