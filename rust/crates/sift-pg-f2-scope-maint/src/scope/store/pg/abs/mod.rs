use sift_pg_base::zero::FromZeros;
pub mod rowbuf;
pub mod skip;
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::pg::part_manifest::sift_pg_w5a_part_granule_dir;
use crate::scope::store::pg::phase_stats::{
    sift_pg_manifest_read_parts, sift_pg_scope_njournals, sift_pg_scope_spec_at,
};
use crate::scope::store::pg::sift_f2s_phase_visit;
use crate::scope::store::structs::{CScopeDv, CScopeDvGran};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry, CXidHorizonCache};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftStatus};
use sift_pg_base::abi::consts_shared::SIFT_H_COMMITTED_OLD;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_f2_storage::host::SiftScopeMetaC;
use sift_pg_f2_storage::manifest::col_delta_overlay::map::build_map;
use sift_pg_f2_storage::storage::col_delta::view::PartDeltas;
pub(crate) const MAX_POINT_ROWS: u32 = sift_pg_base::abi::consts_shared::SIFT_POINT_ROWS_MAX as u32;
pub(crate) use crate::f2::consts::{COL_CMP_GE, COL_CMP_IN, COL_CMP_LE};
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct DvXmaxEntry {
    pub(crate) xmax: u32,
    pub(crate) cmax: u32,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct AbsFindCtx {
    pub(crate) gens: *const u64,
    pub(crate) n: u32,
    pub(crate) descs: *mut CSiftPartDesc,
    pub(crate) pids: *mut u32,
    pub(crate) found: *mut bool,
}
#[repr(C)]
pub(crate) struct RowBufWritable {
    pub(crate) ncols: i32,
    pub(crate) kinds: *mut c_void,
    pub(crate) n: i32,
    pub(crate) max: i32,
    pub(crate) tid: *mut u64,
    pub(crate) xmin: *mut u32,
    pub(crate) cmin: *mut u32,
    pub(crate) subxid: *mut u32,
    pub(crate) keys: *mut c_void,
    pub(crate) i: *mut *mut i64,
    pub(crate) f: *mut *mut f64,
    pub(crate) s: *mut *mut *const c_char,
    pub(crate) slen: *mut *mut u32,
    pub(crate) isnull: *mut *mut bool,
    pub(crate) tag: *mut *mut u8,
    pub(crate) xpay: *mut *mut *const c_char,
    pub(crate) xplen: *mut *mut u32,
    pub(crate) parent: *mut i16,
    pub(crate) ngroups: i16,
    pub(crate) _pad: [u8; 6],
    pub(crate) groups: *mut i16,
    pub(crate) child_off: *mut i16,
    pub(crate) children: *mut i16,
    pub(crate) estart: *mut *mut u32,
    pub(crate) nelem: *mut u32,
}
/* ---- Absorb / Horizon / DV / Col-Delta Orchestration ---- */
pub(crate) unsafe fn sift_pg_xid_horizon_settled_batch(
    hz_u64: u64,
    dg: *const CScopeDvGran,
    settled_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
            crate::host::sift_xid_horizon_init(
                &mut hc,
                sift_pg_core::sys::common::CFullTransactionId { value: hz_u64 },
            );
            let g = &*dg;
            let xmax = g.xmax.cast::<DvXmaxEntry>();
            let settled_out_s = sift_pg_base::guard::opt_slice_mut(settled_out, g.ndead.max(0) as usize);
            for i in 0..g.ndead.max(0) as usize {
                let settled = xmax.is_null()
                    || (*xmax.add(i)).xmax == 0
                    || crate::host::sift_xid_horizon_status(&mut hc, (*xmax.add(i)).xmax) == 1;
                settled_out_s[i] = settled;
            }
        })
    }
}
pub unsafe extern "C" fn sift_rs_f2b_abs_find_cb(
    base: *mut sift_abi::HostRel,
    entry: *const CSiftPartitionEntry,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let c = &*(arg.cast::<AbsFindCtx>());
        let (mut parts, mut np) = (ptr::null_mut(), 0i32);
        {
            crate::pg_result(base.cast(), || {
                sift_pg_manifest_read_parts(base.cast::<sift_abi::HostRel>().as_ref(), entry, &mut parts, &mut np)
            });
            sift_f2s_phase_visit(116);
            let pid = (*entry).part_id as u32;
            for &pj in sift_pg_base::guard::opt_slice(parts, np.max(0) as usize) {
                let gens_s = sift_pg_base::guard::opt_slice(c.gens, c.n as usize);
                let descs_s = sift_pg_base::guard::opt_slice_mut(c.descs, c.n as usize);
                let pids_s = sift_pg_base::guard::opt_slice_mut(c.pids, c.n as usize);
                let found_s = sift_pg_base::guard::opt_slice_mut(c.found, c.n as usize);
                for i in 0..c.n as usize {
                    if gens_s[i] == pj.part_gen {
                        descs_s[i] = pj;
                        pids_s[i] = pid;
                        found_s[i] = true;
                    }
                }
            }
            sift_pg_base::guard::free_opt(parts);
        }
        false
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_manifest_find_part_descs(
    base: &sift_abi::HostRel,
    gens: *const u64,
    ngen: u32,
    descs_out: *mut CSiftPartDesc,
    pids_out: *mut u32,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut ctx = AbsFindCtx { gens, n: ngen, descs: descs_out, pids: pids_out, found: found_out };

            crate::scope::store::pg::access::sift_f2s_pg_manifest_any_partition(
                base.as_ptr(),
                (&raw mut ctx).cast(),
                err,
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_dv_read_for_part(
    base: &sift_abi::HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dv_out: &mut *mut CScopeDv,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *dv_out = ptr::null_mut();
        if (*d).dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(());
        }
        let mut dir = ptr::null();
        sift_pg_w5a_part_granule_dir(base, part, &mut dir)?;
        let ng = ((*(part)).hdr().ngranules) as usize;
        let mut grows = vec![0u16; ng.max(1)];
        for (g, slot) in grows.iter_mut().enumerate().take(ng) {
            *slot = (*dir.add(g)).nrows;
        }
        let grows_ptr = grows.as_ptr();
        let st2 = crate::scope::store::pg::pg_try_copy(|| {
            *dv_out = crate::host::sift_dv_read(base.as_ptr().cast(), d.cast(), part_id, grows_ptr).cast()
        });
        drop(grows);
        st2
    }
}
pub(crate) unsafe fn sift_pg_deltas_unread_part(
    rel: Option<&HostRel>,
    e: *const CSiftPartitionEntry,
    ver: u64,
    seen_u64: u64,
    hz_u64: u64,
    bloom: u64,
    unread_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *unread_out = false;
        sift_f2s_phase_visit(117);
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_part_tail_read(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                e.cast(),
                &raw mut tv,
            );
        })?;
        if !tv.has_col_delta {
            return Ok(());
        }
        let pid = (*e).part_id as u32;
        let mut ha_u3: u64 = 0;
        sift_pg_base::guard::call_host(|err| {
            crate::scope::store::pg::storage::sift_f2s_pg_col_delta_data_head(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                (&raw const tv).cast(),
                u64::from(pid),
                ver,
                &raw mut ha_u3,
                err,
            )
        })?;
        let mut blk = ha_u3 as u32;
        while blk != INVALID_BLOCK_NUMBER {
            let mut min_xid: u64 = 0;
            let mut max_xid: u64 = 0;
            let mut p_bloom: u64 = 0;
            let mut prev_blk_u: u64 = 0;
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_col_delta_disk_reader(
                    rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                    u64::from(pid),
                    ver,
                    u64::from(blk),
                    &raw mut min_xid,
                    &raw mut max_xid,
                    &raw mut p_bloom,
                    &raw mut prev_blk_u,
                    err,
                )
            })?;
            let prev_blk = prev_blk_u as u32;
            if seen_u64 != 0 && max_xid < seen_u64 {
                break;
            }
            if (p_bloom & bloom) != 0 && min_xid < hz_u64 {
                *unread_out = true;
                break;
            }
            blk = prev_blk;
        }
        Ok(())
    }
}
/// # Safety
/// `e` is a partition of the open index `rel`. The answer lives in the current context.
pub(crate) unsafe fn settled_deltas<'a>(
    rel: &HostRel,
    e: *const CSiftPartitionEntry,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    horizon: u64,
) -> Result<Option<PartDeltas<'a>>, sift_host::SiftError> {
    let mut tail = CSiftPartTailView::new_zeroed();
    let mut chain = crate::shared::CSiftColDeltaChain::new_zeroed();
    let mut prune = crate::shared::CSiftColDeltaPrune::new_zeroed();
    prune.part_gen = part_gen;
    unsafe {
        let read = crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_part_tail_read(rel.as_ptr(), e.cast(), &raw mut tail);
            tail.has_col_delta
                && crate::host::sift_col_delta_read_captured_chain(
                    rel.as_ptr(),
                    e.cast(),
                    (&raw const tail).cast(),
                    version,
                    &prune,
                    &raw mut chain,
                )
        })?;
        if !read {
            return Ok(None);
        }
        let mut now = CXidHorizonCache::new_zeroed();
        let now = &raw mut now;
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_xid_horizon_init(now, CFullTransactionId { value: horizon });
        })?;
        let settled = |xmin, _| {
            crate::scope::store::pg::pg_try_copy(|| {
                crate::host::sift_xid_horizon_status(now, xmin) == SIFT_H_COMMITTED_OLD
            })
        };
        use sift_pg_base::pg::{McxtOps as _, McxtRef, xact};
        let cx = McxtRef::from_raw(xact::current_context());
        let (map, why) = build_map(cx, &mut chain, part_gen, ngranules, u32::MAX, u64::MAX, settled, |_| Ok(()))?;
        if let Some(reason) = why {
            crate::scope::store::pg_leaf::sift_pg_seg_corrupt(rel.as_ptr(), part_gen, reason.as_ptr())?;
        }
        Ok(map.map(|m| PartDeltas::new(m.leak())))
    }
}
pub(crate) unsafe fn sift_pg_pair_edits_count(
    rel: &HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: &sift_abi::HostSnap,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            *n_out = u32::MAX;
            let spec = sift_pg_scope_spec_at(rel, ord);
            let nj = sift_pg_scope_njournals(spec.cast()).clamp(0, 3) as usize;
            let mut stamp = [[0u8; 24]; 3];
            let meta = &*m.cast::<crate::f2::cube::abi::SiftScopeMetaC>();
            for j in 0..nj {
                stamp[j] = meta.hdr.stamps[j];
            }
            let mut va_i1: i64 = 0;
            let st = crate::scope::store::pg::storage::sift_f2s_pg_scope_vouch(
                i64::from(ord),
                rel.as_ptr().cast(),
                stamp.as_ptr().cast(),
                snap.as_ptr(),
                &raw mut va_i1,
                err,
            );
            if st != SiftStatus::Ok || va_i1 != 0 {
                return st;
            }
            let mut ch = crate::shared::SiftConnKeysC::default();
            let mut ca_i1: i64 = 0; // SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS
            let st2 = crate::scope::store::pg::storage::sift_f2s_pg_scope_changed(
                i64::from(ord),
                rel.as_ptr().cast(),
                stamp.as_ptr().cast(),
                snap.as_ptr(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                (&raw mut ch).cast(),
                2048,
                0,
                &raw mut ca_i1,
                err,
            );
            if st2 == SiftStatus::Ok && ca_i1 == 0 {
                *n_out = ch.n;
            }
            st2
        }
    })
}
pub(crate) use crate::scope::store::pg::abs::rowbuf::*;
pub(crate) use crate::scope::store::pg::abs::skip::*;
