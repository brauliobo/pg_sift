use super::CRelFileLocator;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::shared::SiftMeasMaskC;
use core::cell::RefCell;
use core::ffi::c_void;
use sift_abi::SiftStatus;
use sift_f2_scope_store::cur_twohop_exec::{
    BridgeLookupRec, CONN_STAMP_BYTES, LocatorKey, RangeResumeState, SCOPE_JOURNALS,
    ScopeRootRingCache, WatermarkState, apply_layout_base_bins, filter_unkept_edits,
    walk_bridge_coverage,
};
use sift_host::SiftError;
use std::collections::HashSet;
sift_pg_base::pg_backend_local! {
    static WATERMARK: RefCell<WatermarkState> = RefCell::new(WatermarkState::default());
    static RANGE_RESUME: RefCell<RangeResumeState> = RefCell::new(RangeResumeState::default());
    static SCOPE_ROOT_CACHE: RefCell<ScopeRootRingCache> = RefCell::new(ScopeRootRingCache::new());
}
#[inline]
fn to_loc(loc: CRelFileLocator) -> LocatorKey {
    LocatorKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}
unsafe fn read_meta_stamps(
    stamps_24: *const u8,
    nj: usize,
) -> [[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS] {
    let mut out = [[0u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];
    if stamps_24.is_null() {
        return out;
    }
    let n = nj.min(SCOPE_JOURNALS);
    let raw = unsafe { opt_slice(stamps_24, n * 24) };
    for j in 0..n {
        out[j].copy_from_slice(&raw[j * 24..j * 24 + CONN_STAMP_BYTES]);
    }
    out
}
unsafe fn read_conn_stamps(stamps_16: *const u8) -> [[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS] {
    let mut out = [[0u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];
    if stamps_16.is_null() {
        return out;
    }
    let raw = unsafe { opt_slice(stamps_16, SCOPE_JOURNALS * CONN_STAMP_BYTES) };
    for j in 0..SCOPE_JOURNALS {
        out[j].copy_from_slice(&raw[j * CONN_STAMP_BYTES..(j + 1) * CONN_STAMP_BYTES]);
    }
    out
}
unsafe fn write_conn_stamps(dst_16: *mut u8, stamps: &[[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS]) {
    let dst = unsafe { opt_slice_mut(dst_16, SCOPE_JOURNALS * CONN_STAMP_BYTES) };
    for j in 0..SCOPE_JOURNALS {
        dst[j * CONN_STAMP_BYTES..(j + 1) * CONN_STAMP_BYTES].copy_from_slice(&stamps[j]);
    }
}
pub(crate) unsafe fn sift_rs_f2b_watermark_ahead(
    loc: CRelFileLocator,
    gen_id: u64,
    meta_stamps_24: *const u8,
    nj: u32,
) -> bool {
    let ms = unsafe { read_meta_stamps(meta_stamps_24, nj as usize) };
    WATERMARK.with(|w| {
        w.borrow()
            .ahead_of_meta(to_loc(loc), gen_id, &ms, nj as usize)
    })
}
pub(crate) unsafe fn sift_rs_f2b_watermark_resolve(
    loc: CRelFileLocator,
    gen_id: u64,
    meta_stamps_24: *const u8,
    nj: u32,
    out_stamps_16: *mut u8,
) {
    unsafe {
        let ms = read_meta_stamps(meta_stamps_24, nj as usize);
        let res = WATERMARK.with(|w| {
            w.borrow()
                .resolve_stamps(to_loc(loc), gen_id, &ms, nj as usize)
        });
        write_conn_stamps(out_stamps_16, &res);
    }
}
pub(crate) unsafe fn sift_rs_f2b_watermark_set(
    loc: CRelFileLocator,
    gen_id: u64,
    stamps_16: *const u8,
) {
    let st = unsafe { read_conn_stamps(stamps_16) };
    WATERMARK.with(|w| w.borrow_mut().update(to_loc(loc), gen_id, st));
}
pub(crate) unsafe fn sift_rs_f2b_range_resume_record(
    loc: CRelFileLocator,
    ord: i32,
    gen_id: u64,
    after_member: i64,
    has_stamps: bool,
    stamps_16: *const u8,
) {
    let st = if has_stamps {
        Some(unsafe { read_conn_stamps(stamps_16) })
    } else {
        None
    };
    RANGE_RESUME.with(|r| {
        r.borrow_mut()
            .record(to_loc(loc), ord, gen_id, after_member, st)
    });
}
pub(crate) fn sift_rs_f2b_range_resume_clear(loc: CRelFileLocator, ord: i32) {
    RANGE_RESUME.with(|r| r.borrow_mut().clear(to_loc(loc), ord));
}
pub(crate) unsafe fn sift_rs_f2b_range_resume_match(
    loc: CRelFileLocator,
    ord: i32,
    meta_gen: u64,
    start_member_out: &mut i64,
    stamps_16_out: *mut u8,
) -> bool {
    let found = RANGE_RESUME.with(|r| r.borrow().match_start(to_loc(loc), ord, meta_gen));
    let Some((start, st)) = found else {
        return false;
    };
    unsafe {
        *start_member_out = start;
        write_conn_stamps(stamps_16_out, &st);
    }
    true
}
pub(crate) fn sift_rs_f2b_range_resume_invalidate() {
    RANGE_RESUME.with(|r| r.borrow_mut().invalidate());
}
pub(crate) unsafe fn sift_rs_f2b_cur_filter_edits(
    keys: *mut i64,
    kept: *const bool,
    n: u32,
    nkeys_filter: u32,
) -> u32 {
    let nu = n as usize;
    let (ks, kopt) = unsafe {
        (
            opt_slice_mut(keys, nu),
            if kept.is_null() {
                None
            } else {
                Some(opt_slice(kept, nu))
            },
        )
    };
    filter_unkept_edits(ks, kopt, nkeys_filter) as u32
}
pub(crate) struct SiftRsF2bAmRootCacheGetArgs<'a0> {
    pub(crate) loc: CRelFileLocator,
    pub(crate) link_blk: u32,
    pub(crate) nlinks: u32,
    pub(crate) link_gen: u64,
    pub(crate) header_out: *mut u8,
    pub(crate) hdr_len: usize,
    pub(crate) root_out: *mut u8,
    pub(crate) root_len: usize,
    pub(crate) found_out: &'a0 mut bool,
}
pub(crate) unsafe fn sift_rs_f2b_am_root_cache_get(
    SiftRsF2bAmRootCacheGetArgs {
        loc,
        link_blk,
        nlinks,
        link_gen,
        header_out,
        hdr_len,
        root_out,
        root_len,
        found_out,
    }: SiftRsF2bAmRootCacheGetArgs<'_>,
) -> bool {
    SCOPE_ROOT_CACHE.with(|c| {
        let cache = c.borrow();
        let Some((found, h, r)) = cache.lookup(to_loc(loc), link_blk, nlinks, link_gen) else {
            return false;
        };
        if h.len() != hdr_len || (found && r.len() != root_len) {
            return false;
        }
        unsafe {
            opt_slice_mut(header_out, hdr_len).copy_from_slice(h);
            if found {
                opt_slice_mut(root_out, root_len).copy_from_slice(r);
            }
            *found_out = found;
        }
        true
    })
}
pub(crate) struct SiftRsF2bAmRootCachePutArgs<'a0> {
    pub(crate) loc: CRelFileLocator,
    pub(crate) link_blk: u32,
    pub(crate) nlinks: u32,
    pub(crate) link_gen: u64,
    pub(crate) found: bool,
    pub(crate) header: &'a0 [u8],
    pub(crate) root: *const u8,
    pub(crate) root_len: usize,
}
pub(crate) unsafe fn sift_rs_f2b_am_root_cache_put(
    SiftRsF2bAmRootCachePutArgs {
        loc,
        link_blk,
        nlinks,
        link_gen,
        found,
        header,
        root,
        root_len,
    }: SiftRsF2bAmRootCachePutArgs<'_>,
) {
    let (h, r) = unsafe {
        (
            header,
            if found {
                opt_slice(root, root_len)
            } else {
                &[]
            },
        )
    };
    SCOPE_ROOT_CACHE.with(|c| {
        c.borrow_mut()
            .insert(to_loc(loc), link_blk, nlinks, link_gen, found, h, r)
    });
}
pub(crate) unsafe fn sift_rs_f2b_layout_apply_base_bins(
    base_nmeas: u32,
    has_base_bins: bool,
    meta_bin_meas: SiftMeasMaskC,
    meta_bin_cuts: *const [f64; 2],
    cfg_bin_meas: &mut SiftMeasMaskC,
    cfg_bin_cuts: *mut [f64; 2],
) {
    let nb = base_nmeas as usize;
    unsafe {
        let mut bm = cfg_bin_meas.to_wire();
        let mc = opt_slice(meta_bin_cuts, nb);
        let cc = opt_slice_mut(cfg_bin_cuts, nb);
        apply_layout_base_bins(nb, has_base_bins, meta_bin_meas.to_wire(), mc, &mut bm, cc);
        *cfg_bin_meas = SiftMeasMaskC::from_wire(bm);
    }
}
pub type BridgeCovLookupFn = unsafe fn(
    crate::scope::store::bridge_rt::bridge_lifecycle::BridgeCovLookupCbArgs,
) -> SiftStatus;
pub(crate) struct SiftRsF2bBridgeCoverageWalkArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) retired: &'a0 [u64],
    pub(crate) live_gens: &'a1 [u64],
    pub(crate) named_gens: &'a2 [u64],
    pub(crate) max_hops: u32,
    pub(crate) ctx: *mut c_void,
    pub(crate) lookup_cb: BridgeCovLookupFn,
    pub(crate) covered_out: &'a3 mut *mut u64,
    pub(crate) ncovered_out: &'a4 mut u32,
    pub(crate) unnamed_rows_out: &'a5 mut u64,
    pub(crate) ok_out: &'a6 mut bool,
}
pub(crate) unsafe fn sift_rs_f2b_bridge_coverage_walk(
    SiftRsF2bBridgeCoverageWalkArgs {
        retired,
        live_gens,
        named_gens,
        max_hops,
        ctx,
        lookup_cb,
        covered_out,
        ncovered_out,
        unnamed_rows_out,
        ok_out,
    }: SiftRsF2bBridgeCoverageWalkArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ret, live_sl, named_sl) = (retired, live_gens, named_gens);
        let live: HashSet<u64> = live_sl.iter().copied().filter(|&g| g != 0).collect();
        let named: HashSet<u64> = named_sl.iter().copied().filter(|&g| g != 0).collect();
        let res = walk_bridge_coverage::<SiftError>(ret, &live, &named, max_hops, |gen_id| {
            let mut found = false;
            let mut old_gens = [0u64; 32];
            let mut old_rows = [0u64; 32];
            let mut new_gens = [0u64; 16];
            let (nold, nnew) = sift_pg_base::guard::host_out((0u32, 0u32), |(nold, nnew), eb| {
                lookup_cb(
                    crate::scope::store::bridge_rt::bridge_lifecycle::BridgeCovLookupCbArgs {
                        ctx,
                        gen_val: gen_id,
                        found_out: &mut found,
                        old_gens: old_gens.as_mut_ptr(),
                        old_rows: old_rows.as_mut_ptr(),
                        nold_out: nold,
                        new_gens: new_gens.as_mut_ptr(),
                        nnew_out: nnew,
                        _err: eb,
                    },
                )
            })?;
            if !found {
                return Ok(None);
            }
            let o = (0..(nold as usize).min(32))
                .map(|i| (old_gens[i], old_rows[i]))
                .collect();
            let n = new_gens[..(nnew as usize).min(16)].to_vec();
            Ok(Some(BridgeLookupRec {
                old_gens: o,
                new_gens: n,
            }))
        })?;
        match res {
            Some((cov, unnamed)) => {
                let ptr = super::state::alloc_copy_host(&cov)?;
                *covered_out = ptr;
                *ncovered_out = cov.len() as u32;
                *unnamed_rows_out = unnamed;
                *ok_out = true;
            }
            None => {
                *covered_out = core::ptr::null_mut();
                *ncovered_out = 0;
                *ok_out = false;
            }
        }
        Ok(())
    }
}
