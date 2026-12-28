use crate::f2::storage::abi::base::{CExtent, CRelFileLocator, pg_alloc};
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry, CStageSliceCursor,
};
use crate::f2::storage::common::{corrupt_err, err_from_buf, oom_err};
use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
const SIFT_EPOCH_NULL: i64 = i64::MIN;
use crate::f2::consts::{
    SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_E_NOT_FOUND, SIFT_TIER_OK,
};
use crate::f2::storage::abi::consts::SIFT_TIER_FETCH_BATCH;
const TIER_REF_SIZE: usize = 96;
use crate::f2::storage::abi::consts::PART_ENTRY_SIZE;
pub use crate::f2::storage::build::core::stage_abi::{CLoserNode, CLoserTree};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColDeltaAnchor {
    pub raw: [u8; 32],
}
const _: () = assert!(core::mem::size_of::<CLoserNode>() == 32);
const _: () = assert!(core::mem::size_of::<CLoserTree>() == 40);
const _: () = assert!(core::mem::size_of::<CColDeltaAnchor>() == 32);
use crate::f2::storage::build::hooks::{
    sift_f2d_mf_read_parts_try, sift_f2d_part_lock_release, sift_f2d_stage_cursor_advance_try,
    sift_f2d_stage_cursor_cmp_tail, sift_f2d_tier_refs_find,
};
use crate::f2::storage::build::metadata_hooks::sift_f2d_mf_read_all_entries_try;
use crate::f2::storage::root::stor::{
    sift_f2d_anchor_lru_evict, sift_f2d_anchor_lru_get, sift_f2d_anchor_lru_put,
    sift_f2d_part_lock_acquire, sift_f2d_stage_check_unique_try, sift_f2d_tier_check_one_try,
    sift_f2d_tier_host_open_try, sift_f2d_tier_host_pf_open_try, sift_f2d_tier_host_prime_try,
    sift_f2d_tier_host_read_ranges_try, sift_f2d_tier_host_read_try, sift_f2d_tier_raise_try,
    sift_f2d_tier_refs_try, sift_f2d_tier_release_one_try,
};
/* ---- 1. build/loser.c ---- */
fn loser_cmp_nodes(lt: &CLoserTree, a: &CLoserNode, b: &CLoserNode) -> c_int {
    unsafe {
        if a.cursor_idx < 0 {
            return c_int::from(b.cursor_idx >= 0);
        }
        if b.cursor_idx < 0 {
            return -1;
        }
        if a.epoch != b.epoch {
            return if a.epoch < b.epoch { -1 } else { 1 };
        }
        if a.key_hi != b.key_hi {
            return if a.key_hi < b.key_hi { -1 } else { 1 };
        }
        if a.key_lo != b.key_lo {
            return if a.key_lo < b.key_lo { -1 } else { 1 };
        }
        let (ca, cb) = (
            *lt.cursors.add(a.cursor_idx as usize),
            *lt.cursors.add(b.cursor_idx as usize),
        );
        sift_f2d_stage_cursor_cmp_tail(ca.cast(), cb.cast(), lt.keys_cover_order)
    }
}
unsafe fn cursor_epoch_id(
    cut: *const CSiftCompactCut,
    spec: &CSiftPartSpec,
    cur: &CStageSliceCursor,
) -> i64 {
    unsafe {
        let slot = (*cut.cast::<CSiftCompactCut>()).slot as usize;
        let tc = spec.time_cols[slot] - 1;
        if tc < 0 {
            return SIFT_EPOCH_NULL;
        }
        let (cols, row) = (cur.cols, cur.row as usize);
        let cv = &*cols.add(tc as usize);
        if cv.all_null || (!cv.isnull.is_null() && *cv.isnull.add(row)) {
            return SIFT_EPOCH_NULL;
        }
        let ts = *cv.i.add(row);
        crate::f2::storage::compact::epoch::sift_epoch_of(cut.cast(), ts)
    }
}
fn node_for_cursor(lt: &CLoserTree, idx: i32) -> CLoserNode {
    unsafe {
        if idx < 0 {
            return CLoserNode {
                cursor_idx: -1,
                _pad: 0,
                epoch: 0,
                key_hi: u64::MAX,
                key_lo: u64::MAX,
            };
        }
        let cur = *lt.cursors.add(idx as usize);
        if cur.is_null() || (*cur).done {
            return CLoserNode {
                cursor_idx: -1,
                _pad: 0,
                epoch: 0,
                key_hi: u64::MAX,
                key_lo: u64::MAX,
            };
        }
        let (key_hi, key_lo, spec) = ((*cur).key_hi, (*cur).key_lo, (*cur).spec);
        let epoch = if !lt.cut.is_null() {
            cursor_epoch_id(lt.cut.cast(), &*(spec), &*(cur))
        } else {
            0
        };
        CLoserNode {
            cursor_idx: idx,
            _pad: 0,
            epoch,
            key_hi,
            key_lo,
        }
    }
}
fn replay_from_leaf(lt: &mut CLoserTree, mut cand: CLoserNode, leaf_idx: i32) {
    unsafe {
        let mut p = ((lt.k_pow2 + leaf_idx) >> 1) as usize;
        while p >= 1 {
            let mut cur = *lt.tree.add(p);
            if loser_cmp_nodes(lt, &cand, &cur) > 0 {
                core::mem::swap(&mut cur, &mut cand);
                *lt.tree.add(p) = cur;
            }
            p >>= 1;
        }
        *lt.tree = cand;
    }
}
pub unsafe fn sift_loser_tree_create(
    cx: *mut HostMemCtx,
    cursors: *mut *mut c_void,
    k: c_int,
    keys_cover_order: bool,
    cut: *const c_void,
) -> *mut CLoserTree {
    unsafe {
        let lt = pg_alloc(cx, core::mem::size_of::<CLoserTree>(), true).cast::<CLoserTree>();
        let kp2 = (k.max(1) as u32).next_power_of_two() as usize;
        let tree =
            pg_alloc(cx, kp2 * core::mem::size_of::<CLoserNode>(), false).cast::<CLoserNode>();
        let ltr = &mut *lt;
        ltr.k = k;
        ltr.k_pow2 = kp2 as c_int;
        ltr.cursors = cursors.cast();
        ltr.keys_cover_order = keys_cover_order;
        ltr.cut = cut;
        ltr.tree = tree;
        let mut win = vec![CLoserNode::default(); 2 * kp2];
        for i in 0..kp2 {
            win[kp2 + i] = node_for_cursor(ltr, if (i as c_int) < k { i as i32 } else { -1 });
        }
        for p in (1..kp2).rev() {
            let l = win[2 * p];
            let r = win[2 * p + 1];
            if loser_cmp_nodes(ltr, &l, &r) <= 0 {
                win[p] = l;
                *tree.add(p) = r;
            } else {
                win[p] = r;
                *tree.add(p) = l;
            }
        }
        *tree = win[1];
        lt
    }
}
pub unsafe fn sift_loser_tree_winner(lt: *const CLoserTree) -> *mut c_void {
    unsafe {
        let ltr = &*lt;
        let idx = (*ltr.tree).cursor_idx;
        if idx >= 0 {
            (*ltr.cursors.add(idx as usize)).cast()
        } else {
            ptr::null_mut()
        }
    }
}
pub unsafe fn sift_loser_tree_advance(p_0: &mut CLoserTree, p_1: &mut c_int) {
    unsafe { pg_global::result(|| sift_rs_loser_tree_advance(&mut *p_0, p_1)) };
}
pub unsafe fn sift_rs_loser_tree_advance(
    ltr: &mut CLoserTree,
    exhausted_idx: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let idx = (*ltr.tree).cursor_idx;
        let cur = *ltr.cursors.add(idx as usize);
        *exhausted_idx = -1;
        let mut has_next = false;
        let mut eb = SiftErrBuf::default();
        let st = sift_f2d_stage_cursor_advance_try(cur.cast(), &mut has_next, &mut eb);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let cand = if has_next {
            node_for_cursor(ltr, idx)
        } else {
            *exhausted_idx = idx;
            CLoserNode {
                cursor_idx: -1,
                _pad: 0,
                epoch: 0,
                key_hi: u64::MAX,
                key_lo: u64::MAX,
            }
        };
        replay_from_leaf(ltr, cand, idx);
        Ok(())
    }
}
/* ---- 2. build/stage_validate.c ---- */
pub unsafe fn sift_rs_f2_stage_check_unique(
    st_ptr: *mut c_void,
    bs: *mut sift_abi::HostF2Build,
    next: *mut c_void,
    ran_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_f2d_stage_check_unique_try(st_ptr.cast(), bs, next.cast(), ran_out, &mut eb)
    };
    if st != sift_abi::SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}
/* ---- 3. tier/check.c + tier/host.c ---- */
#[inline]
fn tier_is_damage(st: c_int) -> bool {
    st == SIFT_TIER_E_NOT_FOUND || st == SIFT_TIER_E_MISMATCH || st == SIFT_TIER_E_CORRUPT
}
pub unsafe extern "C" fn sift_tier_check_remote(p_0: *mut HostRel) {
    unsafe { pg_result(p_0, || sift_rs_tier_check_remote(p_0)) };
}
pub unsafe fn sift_rs_tier_check_remote(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut nents: c_int = 0;
        let mut ents = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_f2d_mf_read_all_entries_try(rel, &mut nents, &mut ents, &mut eb);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let mut nrefs: c_int = 0;
        let mut refs = ptr::null();
        sift_f2d_tier_refs_try(rel, &mut nrefs, &mut refs)?;
        let mut msg: [c_char; 256] = [0; 256];
        for i in 0..(nents.max(0) as usize) {
            let entry = (ents.cast::<u8>().add(i * PART_ENTRY_SIZE)).cast();
            let mut np: c_int = 0;
            let mut parts = ptr::null_mut();
            let mut peb = SiftErrBuf::default();
            let pst = sift_f2d_mf_read_parts_try(rel, entry, &mut np, &mut parts, &mut peb);
            sift_pg_base::pg::error::check_status(pst, &peb)?;
            for p in 0..(np.max(0) as usize) {
                let desc = &*parts.cast::<CSiftPartDesc>().add(p);
                if (desc.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
                    continue;
                }
                let pgen = desc.part_gen;
                let tref = if refs.is_null() {
                    ptr::null()
                } else {
                    sift_f2d_tier_refs_find(refs, nrefs, pgen)
                };
                if tref.is_null() {
                    return Err(corrupt_err(format!(
                        "Part {pgen} is in object storage and the tier directory has no ref for it."
                    )));
                }
                let mut tst: c_int = 0;
                sift_f2d_tier_check_one_try(
                    rel,
                    pgen,
                    tref,
                    &mut tst,
                    msg.as_mut_ptr(),
                    msg.len(),
                )?;
                if tier_is_damage(tst) {
                    let m = core::ffi::CStr::from_ptr(msg.as_ptr())
                        .to_str()
                        .unwrap_or("damaged object");
                    return Err(corrupt_err(format!(
                        "Part {pgen}: its object in the store is not sound: {m}."
                    )));
                }
                if tst != SIFT_TIER_OK {
                    let mut teb = SiftErrBuf::default();
                    let rst2 = sift_f2d_tier_raise_try(
                        tst,
                        msg.as_ptr(),
                        c"cannot check a part in object storage".as_ptr(),
                        &mut teb,
                    );
                    return Err(err_from_buf(rst2, &teb));
                }
            }
        }
        let _ = (TIER_REF_SIZE, SIFT_TIER_FETCH_BATCH, oom_err);
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_open(
    p_0: *mut HostRel,
    p_1: *const CSiftPartDesc,
    p_2: *mut *mut c_char,
    p_3: *mut u32,
    p_4: *mut *mut sift_abi::handles::SiftTierRemote,
) {
    unsafe {
        pg_result(p_0, || {
            sift_rs_tier_host_open(p_0, p_1, p_2, p_3, p_4.cast())
        })
    };
}
pub unsafe fn sift_rs_tier_host_open(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
    image: *mut *mut c_char,
    image_len: *mut u32,
    remote: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pgen = (*d.cast::<CSiftPartDesc>()).part_gen;
        sift_f2d_tier_host_open_try(rel, pgen, image, image_len, remote)?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_tier_host_prime(
    p_0: *mut HostRel,
    p_1: *const *const CSiftPartDesc,
    p_2: c_int,
) {
    unsafe { pg_result(p_0, || sift_rs_tier_host_prime(p_0, p_1.cast(), p_2)) };
}
pub unsafe fn sift_rs_tier_host_prime(
    rel: *mut HostRel,
    parts: *const *const c_void,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2d_tier_host_prime_try(rel, parts, n) }?;
    Ok(())
}
pub unsafe extern "C" fn sift_tier_host_pf_open(
    p_0: *mut HostRel,
    p_1: *mut sift_abi::handles::SiftTierRemote,
) -> *mut c_void {
    unsafe {
        pg_result_out(p_0, core::ptr::null_mut(), |out| {
            sift_rs_tier_host_pf_open(p_0, p_1.cast(), out)
        })
    }
}
pub unsafe fn sift_rs_tier_host_pf_open(
    rel: *mut HostRel,
    remote: *mut c_void,
    pf_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if remote.is_null() {
            *pf_out = ptr::null_mut();
            return Ok(());
        }
        sift_f2d_tier_host_pf_open_try(rel, remote, pf_out)?;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_read(
    p_0: *mut HostRel,
    p_1: *mut sift_abi::handles::SiftTierRemote,
    p_2: u64,
    p_3: u64,
    p_4: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(p_0, || {
            sift_rs_tier_host_read(p_0, p_1.cast(), p_2, p_3, p_4.cast())
        })
    };
}
pub(crate) unsafe fn sift_rs_tier_host_read(
    rel: *mut HostRel,
    remote: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_f2d_tier_host_read_try(rel, remote, off, len, dst, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}
pub unsafe fn sift_rs_tier_host_read_ranges(
    rel: *mut HostRel,
    remote: *mut c_void,
    ranges: *const c_void,
    n: c_int,
    dst_base: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    if n <= 0 {
        return Ok(());
    }
    unsafe { sift_f2d_tier_host_read_ranges_try(rel, remote, ranges, n, dst_base) }?;
    Ok(())
}
pub fn sift_tier_lock_compaction(rel: *mut HostRel, part_id: u64) -> bool {
    sift_f2d_part_lock_acquire(rel, part_id, 0, true)
}
pub unsafe fn sift_tier_unlock_compaction(rel: *mut HostRel, part_id: u64) {
    unsafe { sift_f2d_part_lock_release(rel, part_id, 0) };
}
pub fn sift_tier_lock_part(rel: *mut HostRel, part_id: u64) {
    let _ = sift_f2d_part_lock_acquire(rel, part_id, 1, false);
}
pub unsafe fn sift_tier_unlock_part(rel: *mut HostRel, part_id: u64) {
    unsafe { sift_f2d_part_lock_release(rel, part_id, 1) };
}
#[derive(Debug)]
pub struct SiftTierReleaseExtentsArgs<'a0> {
    pub p_0: *mut HostRel,
    pub p_1: u64,
    pub p_2: *const c_void,
    pub p_3: c_int,
    pub p_4: *const u64,
    pub p_5: c_int,
    pub p_6: bool,
    pub p_7: &'a0 mut *mut CExtent,
}
pub unsafe fn sift_tier_release_extents(
    SiftTierReleaseExtentsArgs {
        p_0,
        p_1,
        p_2,
        p_3,
        p_4,
        p_5,
        p_6,
        p_7,
    }: SiftTierReleaseExtentsArgs<'_>,
) -> c_int {
    unsafe {
        pg_result_out(p_0, 0, |out| {
            sift_rs_tier_release_extents(SiftRsTierReleaseExtentsArgs {
                rel: p_0,
                part_id: p_1,
                parts: p_2.cast(),
                nparts: p_3,
                gens: p_4,
                ngens: p_5,
                dropped: p_6,
                out_ptr: p_7,
                n_out: out,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftRsTierReleaseExtentsArgs<'a0> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub parts: *const CSiftPartDesc,
    pub nparts: c_int,
    pub gens: *const u64,
    pub ngens: c_int,
    pub dropped: bool,
    pub out_ptr: &'a0 mut *mut CExtent,
    pub n_out: *mut c_int,
}
pub unsafe fn sift_rs_tier_release_extents(
    SiftRsTierReleaseExtentsArgs {
        rel,
        part_id,
        parts,
        nparts,
        gens,
        ngens,
        dropped,
        out_ptr,
        n_out,
    }: SiftRsTierReleaseExtentsArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut by_gen: Vec<(u64, usize)> = Vec::with_capacity(nparts.max(0) as usize);
        let parts_p = parts.cast::<CSiftPartDesc>();
        for i in 0..(nparts.max(0) as usize) {
            let pgen = (*parts_p.add(i)).part_gen;
            by_gen.push((pgen, i));
        }
        sift_host::sort::sort_unstable_by_key(&mut by_gen[..], |&(g, _)| g);
        let gslice = if ngens <= 0 || gens.is_null() {
            &[]
        } else {
            slice::from_raw_parts(gens, ngens as usize)
        };
        let mut v = ptr::null_mut();
        let mut n: c_int = 0;
        let mut checked = false;
        for &g in gslice {
            let Ok(pos) = by_gen.binary_search_by_key(&g, |&(pg, _)| pg) else {
                continue;
            };
            let dp = parts_p.add(by_gen[pos].1);
            let (flags, eflags) = ((*dp).flags, (*dp).ext_flags);
            let d = dp.cast::<u8>();
            if !dropped
                && ((eflags & SIFT_PART_EXT_REMOTE) != 0
                    || (flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0)
            {
                continue;
            }
            sift_f2d_tier_release_one_try(
                rel,
                part_id as u32,
                d.cast(),
                dropped,
                &mut checked,
                &mut v,
                &mut n,
            )?;
        }
        *out_ptr = v;
        *n_out = n;
        Ok(())
    }
}
/* ---- 4. core/f2/manifest/anchor.c ---- */
pub fn sift_mf_anchor_evict() -> bool {
    unsafe { sift_f2d_anchor_lru_evict() }
}
pub unsafe fn sift_mf_anchor_get(
    loc: *const CRelFileLocator,
    entry: *const CSiftPartitionEntry,
    out: *mut CColDeltaAnchor,
) -> bool {
    unsafe {
        let ent = &*entry.cast::<CSiftPartitionEntry>();
        sift_f2d_anchor_lru_get(loc, ent.part_id, ent.manifest_gen, ent.manifest_blk, out)
    }
}
pub unsafe fn sift_mf_anchor_put(
    loc: *const CRelFileLocator,
    entry: *const CSiftPartitionEntry,
    a: CColDeltaAnchor,
) {
    unsafe {
        let ent = &*entry.cast::<CSiftPartitionEntry>();
        if ent.manifest_gen == 0 {
            return;
        }
        sift_f2d_anchor_lru_put(loc, ent.part_id, ent.manifest_gen, ent.manifest_blk, &a);
    }
}
