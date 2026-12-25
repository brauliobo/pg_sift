//! Live Rust replacement for `src/col/f2/cube/assemble_em.c`.
//!
//! Entity-month incremental refresh helpers (`sift_refresh_job_changed`,
//! `sift_refresh_part_local_em`, `sift_refresh_partial_em`) and in-place
//! section patching (`sift_refresh_try_patch`).

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_L2_YEAR, SEC_SCOPE_MONTHMAP,
    SEC_SCOPE_TOPK, SIFT_ENT_MONTH_MAGIC, SIFT_L1_HAS_BLOOM, SIFT_L1_REL_OFF, SIFT_L2_CELL_REL,
    SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_TOPK, SIFT_L2_REL_OFF, SIFT_SCOPE_L1_CAP,
    SIFT_SCOPE_SECTIONS_CAP, SIFT_SCOPE_UNASSIGNED_KEY, SIFT_SEC_FOOTER_OFF64, SIFT_SMETA_DSETS,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L0_OFF64, SIFT_SMETA_L1_OFF64, SIFT_SMETA_NULL_FILTERED,
    SIFT_SMETA_OFF64, SIFT_SMETA_TOPK_DELTA, SIFT_SMETA_TOPK_WIDE, SIFT_SMETA_VAR_TOPK, SiftEmitC,
    SiftOptWritersC, SiftRefreshJobSnapC, SiftRefreshSpecInfoC, SiftScopeDayBlockEntryC,
    SiftScopeDirtyC, SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC, SiftScopeGranCubeC,
    SiftScopeGranHeadC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopePoolC, SiftScopeRowsFullC, SiftScopeSecEntryC, SiftScopeSectionC, SiftScopeWriteC,
    SiftScopeYearCellC, sift_f2a_allocset_create, sift_f2a_bytes_read, sift_f2a_gran_source_caps,
    sift_f2a_gran_source_cube_direct, sift_f2a_gran_source_head, sift_f2a_gran_source_rows_direct,
    sift_f2a_mcxt_delete, sift_f2a_mcxt_reset, sift_f2a_mcxt_switch, sift_f2a_rjob_add_stats,
    sift_f2a_rjob_get, sift_f2a_rjob_set_changed, sift_f2a_rjob_spec_info, sift_f2a_scope_node_at,
    sift_f2a_scope_write_pad,
};
use crate::f2a_cube_ffi::emit::{
    scope_l2_base, scope_monthmap_offset, sift_emit_end_section, sift_emit_relocate_l1_node,
    sift_rs_f2a_emit_begin_section, sift_rs_f2a_emit_l0_section, sift_rs_f2a_emit_tail_sections,
    sift_rs_f2a_scope_stream_range,
};
use crate::f2a_cube_ffi::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_set_opt, sift_rs_f2a_emit_stream_begin,
    sift_rs_f2a_emit_stream_finish,
};
use crate::f2a_cube_ffi::ent_month::{
    sift_em_drop, sift_em_set_part, sift_rs_f2a_em_add_row_map, sift_rs_f2a_em_begin,
    sift_rs_f2a_em_finish, sift_rs_f2a_em_fold_granule,
};
use crate::f2a_cube_ffi::ent_month_read::{
    sift_rs_f2a_em_has_parts, sift_rs_f2a_em_merge_filtered, sift_rs_f2a_em_merge_filtered_parts,
    sift_rs_f2a_em_merge_sections, sift_rs_f2a_em_nentries,
};
use crate::f2a_cube_ffi::join::sift_rs_f2a_join_rec_copy_stream;
use crate::f2a_cube_ffi::kept::sift_rs_f2a_refresh_kept_load;
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_meta_close,
    sift_rs_f2a_scope_meta_open_range, sift_rs_f2a_scope_node_hits_any,
    sift_rs_f2a_scope_node_refs,
};
use crate::f2a_cube_ffi::opt_stream::{
    sift_opt_writers_init, sift_rs_f2a_opt_writers_close, sift_rs_f2a_opt_writers_seed,
};
use crate::f2a_cube_ffi::pair_ckpt_cow::sift_rs_f2a_pck2_collect_node_ents;
use crate::f2a_cube_ffi::part_contrib::{sift_scope_part_id_in, sift_u64_in_sorted};
use crate::f2a_cube_ffi::pool::{sift_rs_f2a_scpool_init, sift_scpool_close, sift_scpool_section};
use crate::f2a_cube_ffi::ring_io::{
    sift_rs_f2a_scope_topk_append_blocks, sift_rs_f2a_scope_topk_can_append,
};
use crate::f2a_cube_ffi::route::{sift_rs_f2a_scope_ent_route, sift_rs_f2a_scope_member_keys};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

const EM_AFFECTED_CAP: usize = 4096;
const EM_UNMAPPED_SCAN_MAX: u64 = 1024;
const SIFT_ROUTE_NONE: u32 = 0;

#[inline]
fn bit_test(bits: &[u64], g: u32) -> bool {
    (bits[(g >> 6) as usize] & (1u64 << (g & 63))) != 0
}

#[inline]
fn bit_set(bits: &mut [u64], g: u32) {
    bits[(g >> 6) as usize] |= 1u64 << (g & 63);
}

#[inline]
fn scope_ring_offset(r: &SiftScopeL2RootC) -> u64 {
    (u64::from(r.reserved0) << 32) | u64::from(r.topk_off)
}

fn set_meets_i64(sorted: &[i64], lo: i64, hi: i64) -> bool {
    let idx = sorted.partition_point(|&v| v < lo);
    idx < sorted.len() && sorted[idx] <= hi
}

unsafe fn em_collect_section_ents(
    sec: *const SiftScopeSectionC,
    out: &mut Vec<i64>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sec` is valid.
    let slen = unsafe { (*sec).len };
    let hsz = size_of::<SiftScopeEntityMonthHeaderC>() as u64;
    if slen < hsz {
        return SiftStatus::Ok;
    }
    // SAFETY: reads section footer header.
    let hdr: SiftScopeEntityMonthHeaderC =
        match unsafe { crate::f2a_cube_ffi::read_pod(sec.cast::<c_void>(), slen - hsz, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    if hdr.magic != SIFT_ENT_MONTH_MAGIC || hdr.nentries == 0 {
        return SiftStatus::Ok;
    }
    let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    let mut buf = [SiftScopeEntityMonthEntryC::default(); 64];
    let mut prev = 0i64;
    let mut have = false;
    let mut pos = 0u32;
    while pos < hdr.nentries {
        let take = 64u32.min(hdr.nentries - pos);
        // SAFETY: reads entry batch.
        if let Err(st) = unsafe {
            crate::f2a_cube_ffi::read_bytes(
                sec.cast::<c_void>(),
                hdr.entries_off + u64::from(pos) * esz,
                u64::from(take) * esz,
                buf.as_mut_ptr().cast::<c_void>(),
                err,
            )
        } {
            return st;
        }
        for e in buf.iter().take(take as usize) {
            if !have || e.entity_id != prev {
                out.push(e.entity_id);
                prev = e.entity_id;
                have = true;
            }
        }
        pos += take;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_refresh_job_changed`.
///
/// # Safety
/// `job` and `dirty` (for `ndirty`) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_refresh_job_changed(
    job: *mut c_void,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut v: Vec<i64> = Vec::new();
    for d in 0..(ndirty as usize) {
        // SAFETY: `d < ndirty`.
        let dr = unsafe { &*dirty.add(d) };
        if dr.nmembers > 0 && !dr.members.is_null() {
            // SAFETY: `dr.members` has `dr.nmembers` entries.
            v.extend_from_slice(unsafe {
                core::slice::from_raw_parts(dr.members, dr.nmembers as usize)
            });
        }
    }
    v.sort_unstable();
    v.dedup();
    let ptr = if v.is_empty() {
        ptr::null_mut()
    } else {
        // SAFETY: allocates PG-owned `changed` array.
        let p = unsafe { palloc(v.len() * 8, false) }.cast::<i64>();
        // SAFETY: copies deduped IDs.
        unsafe { ptr::copy_nonoverlapping(v.as_ptr(), p, v.len()) };
        p
    };
    // SAFETY: stores `changed` and `nchanged` on `job`.
    unsafe { sift_f2a_rjob_set_changed(job, ptr, v.len() as u32) };
    SiftStatus::Ok
}

unsafe fn em_old_keys(
    snap: &SiftRefreshJobSnapC,
    e: i64,
    keys: &mut Vec<i64>,
    added_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `snap.old` is valid.
    let oldr = unsafe { &*snap.old };
    let before = keys.len();
    let mut kbuf = [0i64; 32];
    if oldr.pair_ckpt_v2.len > 0 || oldr.member_keys.len > 0 {
        let mut big = Vec::new();
        let mut nk = 0u32;
        // SAFETY: reads member keys into `kbuf`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_member_keys(
                snap.old.cast::<c_void>(),
                e,
                kbuf.as_mut_ptr(),
                kbuf.len() as u32,
                &mut nk,
                err,
            )
        });
        let slice = if (nk as usize) > kbuf.len() {
            big.resize(nk as usize, 0i64);
            let mut nk2 = 0u32;
            // SAFETY: reads all `nk` keys.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_member_keys(
                    snap.old.cast::<c_void>(),
                    e,
                    big.as_mut_ptr(),
                    nk,
                    &mut nk2,
                    err,
                )
            });
            &big[..nk2 as usize]
        } else {
            &kbuf[..nk as usize]
        };
        keys.extend_from_slice(slice);
    }
    if oldr.ent_route.len > 0 {
        let mut big = Vec::new();
        let mut nh = 0u32;
        let mut rc = 0u32;
        // SAFETY: queries entity route.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_ent_route(
                snap.old.cast::<c_void>(),
                e,
                kbuf.as_mut_ptr(),
                kbuf.len() as u32,
                &mut nh,
                &mut rc,
                err,
            )
        });
        if rc != SIFT_ROUTE_NONE && nh > 0 {
            let slice = if (nh as usize) > kbuf.len() {
                big.resize(nh as usize, 0i64);
                let mut nh2 = 0u32;
                // SAFETY: reads all `nh` routed homes.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scope_ent_route(
                        snap.old.cast::<c_void>(),
                        e,
                        big.as_mut_ptr(),
                        nh,
                        &mut nh2,
                        &mut rc,
                        err,
                    )
                });
                &big[..nh2 as usize]
            } else {
                &kbuf[..nh as usize]
            };
            keys.extend(
                slice
                    .iter()
                    .copied()
                    .filter(|&k| k != SIFT_SCOPE_UNASSIGNED_KEY),
            );
        }
    }
    if oldr.pair_ckpt_v2.len == 0
        && oldr.member_keys.len == 0
        && oldr.ent_route.len == 0
        && !snap.pairs.is_null()
    {
        let changed = if snap.nchanged > 0 && !snap.changed.is_null() {
            // SAFETY: `snap.changed` is sorted with `snap.nchanged` entries.
            unsafe { core::slice::from_raw_parts(snap.changed, snap.nchanged as usize) }
        } else {
            &[]
        };
        if changed.binary_search(&e).is_err() {
            // SAFETY: iterates owner keys of `e` in `snap.pairs`.
            let st = unsafe {
                crate::f2a_cube_ffi::pairmap::for_each_owner_key(snap.pairs, e, err, |kv| {
                    keys.push(kv);
                    SiftStatus::Ok
                })
            };
            crate::try_status!(st);
        }
    }
    *added_out = (keys.len() - before) as u32;
    SiftStatus::Ok
}

unsafe fn em_collect_affected_ents(
    snap: &SiftRefreshJobSnapC,
    fresh: *const SiftScopeMetaC,
    added_grans: u64,
    out: &mut Vec<i64>,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    // SAFETY: `snap.old` and `fresh` are valid.
    let (oldr, freshr) = unsafe { (&*snap.old, &*fresh) };
    if added_grans > 0 && freshr.entity_month.len > 0 {
        // SAFETY: collects entities from fresh entity_month.
        crate::try_status!(unsafe { em_collect_section_ents(&freshr.entity_month, out, err) });
    }
    // Collect unmapped entities + changed members
    if snap.nchanged > 0 && !snap.changed.is_null() {
        // SAFETY: `snap.changed` has `snap.nchanged` entries.
        out.extend_from_slice(unsafe {
            core::slice::from_raw_parts(snap.changed, snap.nchanged as usize)
        });
    }
    let mut old_ents = Vec::new();
    // SAFETY: collects entities from old entity_month.
    crate::try_status!(unsafe { em_collect_section_ents(&oldr.entity_month, &mut old_ents, err) });
    let mut tmp_keys = Vec::new();
    for &eid in &old_ents {
        tmp_keys.clear();
        let mut added = 0u32;
        // SAFETY: resolves old keys for `eid`.
        crate::try_status!(unsafe { em_old_keys(snap, eid, &mut tmp_keys, &mut added, err) });
        if added == 0 {
            out.push(eid);
        }
    }
    for p in 0..(snap.nplans as usize) {
        // SAFETY: `p < snap.nplans`.
        let pl = unsafe { &*snap.plans.add(p) };
        if pl.old.is_null() || pl.dirty_node.is_null() {
            continue;
        }
        // SAFETY: `pl.old` is non-null.
        let (l1_first, l1_count) = unsafe { ((*pl.old).l1_first, (*pl.old).l1_count) };
        for i in 0..l1_count {
            // SAFETY: `i < l1_count`.
            if !unsafe { *pl.dirty_node.add(i as usize) } {
                continue;
            }
            let mut nd = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node `l1_first + i`.
            crate::try_status!(unsafe {
                sift_f2a_scope_node_at(snap.old.cast::<c_void>(), l1_first + i, &mut nd, err)
            });
            if (nd.flags & SIFT_L1_HAS_BLOOM) == 0 && nd.bloom_len > 0 {
                let boff = if (nd.flags & SIFT_L1_REL_OFF) != 0 {
                    let mut b = 0u64;
                    // SAFETY: resolves 64-bit L1 base offset.
                    crate::try_status!(unsafe {
                        sift_rs_f2a_scope_l1_base(snap.old, &nd, &mut b, err)
                    });
                    b + u64::from(nd.bloom_off)
                } else {
                    u64::from(nd.bloom_off)
                };
                let nm = (nd.bloom_len as usize) / 8;
                let mut buf = vec![0i64; nm];
                if nm > 0 {
                    // SAFETY: reads exact member list.
                    crate::try_status!(unsafe {
                        sift_f2a_bytes_read(
                            ptr::from_ref(&oldr.l1).cast::<c_void>(),
                            boff,
                            (nm * 8) as u64,
                            buf.as_mut_ptr().cast::<c_void>(),
                            err,
                        )
                    });
                    out.extend_from_slice(&buf);
                }
            } else if nd.member_count > 0 {
                if snap.sub.is_null() {
                    out.clear();
                    return SiftStatus::Ok;
                }
                let mut pg_ents: *mut i64 = ptr::null_mut();
                let mut pg_n = 0u32;
                let mut pg_cap = 0u32;
                // SAFETY: collects candidate members from `snap.sub` matching node Bloom.
                let st = unsafe {
                    sift_rs_f2a_pck2_collect_node_ents(
                        snap.old,
                        &nd,
                        snap.sub,
                        &mut pg_ents,
                        &mut pg_n,
                        &mut pg_cap,
                        err,
                    )
                };
                if st.is_ok() && pg_n > 0 && !pg_ents.is_null() {
                    // SAFETY: copies collected entities.
                    out.extend_from_slice(unsafe {
                        core::slice::from_raw_parts(pg_ents, pg_n as usize)
                    });
                }
                // SAFETY: frees temporary PG array.
                unsafe { pfree(pg_ents.cast::<c_void>()) };
                crate::try_status!(st);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    *ok_out = true;
    SiftStatus::Ok
}

unsafe fn em_mark_affected_granules(
    snap: &SiftRefreshJobSnapC,
    src: *const c_void,
    affected: &[i64],
    live_old_grans: u64,
    scan_bits: &mut [u64],
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    let nwords = (u64::from(snap.all_lo).div_ceil(64) as usize).max(1);
    let mut live_bits = vec![0u64; nwords];
    for p in 0..(snap.nparts as usize) {
        // SAFETY: `p < snap.nparts`.
        let pe = unsafe { &*snap.parts.add(p) };
        if pe.part_gen == 0 || pe.base_granule_idx >= snap.all_lo {
            continue;
        }
        let end = (pe.base_granule_idx + pe.ngranules).min(snap.all_lo);
        for g in pe.base_granule_idx..end {
            bit_set(&mut live_bits, g);
        }
    }
    let mut keys = Vec::new();
    let mut unmapped = Vec::new();
    for &eid in affected {
        let mut added = 0u32;
        // SAFETY: resolves old keys for `eid`.
        crate::try_status!(unsafe { em_old_keys(snap, eid, &mut keys, &mut added, err) });
        if added == 0 {
            unmapped.push(eid);
        }
    }
    keys.sort_unstable();
    keys.dedup();
    for &k in &keys {
        let mut rbuf = SiftScopeL2RootC::default();
        let mut _ord = 0u32;
        let mut found_p: *const SiftScopeL2RootC = ptr::null();
        // SAFETY: looks up key in `snap.old`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_l2_find_ord(snap.old, k, &mut rbuf, &mut _ord, &mut found_p, err)
        });
        if found_p.is_null() {
            continue;
        }
        for i in 0..rbuf.l1_count {
            let mut nd = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node.
            crate::try_status!(unsafe {
                sift_f2a_scope_node_at(snap.old.cast::<c_void>(), rbuf.l1_first + i, &mut nd, err)
            });
            let mut hits = false;
            // SAFETY: tests if node hits any affected member.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_node_hits_any(
                    snap.old,
                    &nd,
                    affected.as_ptr(),
                    affected.len() as u32,
                    &mut hits,
                    err,
                )
            });
            if !hits {
                continue;
            }
            if usize::from(nd.nrefs) > SIFT_SCOPE_L1_CAP {
                let msg = format!("scope refresh em: node of {} refs", nd.nrefs);
                return set_err(err, SiftStatus::ErrInvariant, &msg);
            }
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut _nr = 0u32;
            // SAFETY: reads node refs.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_node_refs(snap.old, &nd, refs.as_mut_ptr(), &mut _nr, err)
            });
            for r in refs.iter().take(usize::from(nd.nrefs)) {
                let g = r.global_granule_idx;
                if g < snap.all_lo && bit_test(&live_bits, g) {
                    if !snap.part_ids.is_null() && snap.ndirty_part_ids > 0 {
                        // SAFETY: looks up owning partition id of `g`.
                        let pid = unsafe {
                            sift_scope_part_id_in(
                                snap.parts,
                                snap.base_order,
                                snap.part_ids,
                                snap.nparts,
                                g,
                            )
                        };
                        // SAFETY: checks if `pid` is in `dirty_part_ids`.
                        if pid != 0
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            && !unsafe {
                                sift_u64_in_sorted(snap.dirty_part_ids, snap.ndirty_part_ids, pid)
                            }
                        {
                            return SiftStatus::Ok;
                        }
                    }
                    bit_set(scan_bits, g);
                }
            }
        }
    }
    if !unmapped.is_empty() {
        if live_old_grans > EM_UNMAPPED_SCAN_MAX {
            return SiftStatus::Ok;
        }
        for g in 0..snap.all_lo {
            if !bit_test(&live_bits, g) || bit_test(scan_bits, g) {
                continue;
            }
            let mut h = MaybeUninit::<SiftScopeGranHeadC>::zeroed();
            // SAFETY: reads granule head `g`.
            crate::try_status!(unsafe { sift_f2a_gran_source_head(src, g, h.as_mut_ptr(), err) });
            // SAFETY: initialized above.
            let h = unsafe { h.assume_init() };
            if h.nrows > 0
                && (!h.member.has_min_max || set_meets_i64(&unmapped, h.member.min, h.member.max))
            {
                bit_set(scan_bits, g);
            }
        }
    }
    *ok_out = true;
    SiftStatus::Ok
}

unsafe fn em_fold_whole(
    acc: *mut crate::f2a_cube_ffi::abi::SiftEntityMonthAccC,
    src: *const c_void,
    g: u32,
    h: &SiftScopeGranHeadC,
    has_time: bool,
    is_excl: u8,
    has_rows: bool,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    if has_rows {
        let mut _used = false;
        // SAFETY: folds single-member granule.
        let st = unsafe {
            sift_rs_f2a_em_fold_granule(
                acc,
                src,
                g,
                h,
                ptr::null(),
                has_time,
                is_excl,
                &mut _used,
                err,
            )
        };
        if st.is_ok() {
            *ok_out = true;
        }
        return st;
    }
    if has_time && h.time.nnull > 0 && h.time.nnull < h.nrows {
        return SiftStatus::Ok;
    }
    let mut gc = MaybeUninit::<SiftScopeGranCubeC>::zeroed();
    // SAFETY: fetches granule cube.
    crate::try_status!(unsafe { sift_f2a_gran_source_cube_direct(src, g, gc.as_mut_ptr(), err) });
    // SAFETY: `gc` was populated.
    let gcr = unsafe { gc.assume_init_ref() };
    if has_time && h.time.nnull == 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let no_mo = gcr.months.is_null() || unsafe { (*gcr.months).n == 0 };
        if no_mo {
            return SiftStatus::Ok;
        }
    }
    let mut _used = false;
    // SAFETY: folds granule cube.
    let st = unsafe {
        sift_rs_f2a_em_fold_granule(acc, src, g, h, gcr, has_time, is_excl, &mut _used, err)
    };
    if st.is_ok() {
        *ok_out = true;
    }
    st
}

pub(crate) mod patch_sec;
pub(crate) mod rebuild;
pub(crate) mod try_patch;

pub use rebuild::*;
pub use try_patch::*;

use patch_sec::{begin_concat_sec, patch_desc_section, read_sec_footer};
