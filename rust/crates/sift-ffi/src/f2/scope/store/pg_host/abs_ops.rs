//! Rust orchestration replacing the loops and multi-step sequences from
//! `f2_scope_pg_abs_leaf.c`, `f2_scope_pg_gran.c`, `f2_scope_pg_cfg_leaf.c`
//! (granule/skip/keyset), and `f2_scope_pg_w5a_leaf.c` (preagg/href/rowbuf).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2::cube::abi::{SiftScopeAbsorbedCellC, SiftScopeLeafAggC, SiftScopeShapeC};
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::tid_ffi::CTidHashHit;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_core_ffi::xid_cache::CXidHorizonCache;
use crate::r3_f2_gp_ffi::del_ops_ffi::delete::CTidHashHdr;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::cfg_structs::{CChunkRef, CF2Store, CGranuleView, CPartDict, CRowBuf};
use super::super::map_cells::CSiftStrCell;
use super::super::members_scan_rt::CColVal;
use super::super::misc_utils::{sift_scope_xs, xs_on};
use super::super::over_core::CSiftF2ScopeCell;
use super::super::store_structs::CSiftPart;
use super::super::structs::{CScopeDv, CScopeDvGran, CScopeParts, CScopeSlot};
use super::super::w5a_structs::CSiftZone;
use super::leaves_a::{
    sift_pg_f2_delta_attnum, sift_pg_manifest_read_parts, sift_pg_mcxt_switch,
    sift_pg_rowbuf_is_group, sift_pg_scope_njournals, sift_pg_scope_spec_at,
    sift_pg_store_is_table,
};
use super::leaves_b::{
    sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_strs, sift_pg_part_dict_load,
    sift_pg_w4_granule_open_part, sift_pg_w4_granule_tags, sift_pg_w4_preagg_gran_read,
    sift_pg_w5a_part_granule_dir, sift_pg_w5a_rowbuf_new,
};
use super::{F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_q, sift_f2s_phase_visit};

#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
pub(super) const SIFT_POINT_ROWS_MAX: u32 = 2048;
pub(super) const COLOP_IN: i32 = sift_abi::col::SIFT_COLOP_IN as i32;
pub(super) const COLOP_GE: i32 = sift_abi::col::SIFT_COLOP_GE as i32;
pub(super) const COLOP_LE: i32 = sift_abi::col::SIFT_COLOP_LE as i32;

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct DvXmaxEntry {
    pub(super) xmax: u32,
    pub(super) cmax: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct AbsFindCtx {
    pub(super) gens: *const u64,
    pub(super) n: u32,
    pub(super) descs: *mut CSiftPartDesc,
    pub(super) pids: *mut u32,
    pub(super) found: *mut bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct L0HeapRef {
    pub(super) ctid_hi: u16,
    pub(super) ctid_lo: u16,
    pub(super) ctid_pos: u16,
    pub(super) _pad: u16,
    pub(super) xmin: u32,
}

#[repr(C)]
pub(super) struct RowBufWritable {
    pub(super) ncols: i32,
    pub(super) kinds: *mut c_void,
    pub(super) n: i32,
    pub(super) max: i32,
    pub(super) tid: *mut u64,
    pub(super) xmin: *mut u32,
    pub(super) cmin: *mut u32,
    pub(super) subxid: *mut u32,
    pub(super) keys: *mut c_void,
    pub(super) i: *mut *mut i64,
    pub(super) f: *mut *mut f64,
    pub(super) s: *mut *mut *const c_char,
    pub(super) slen: *mut *mut u32,
    pub(super) isnull: *mut *mut bool,
    pub(super) tag: *mut *mut u8,
    pub(super) xpay: *mut *mut *const c_char,
    pub(super) xplen: *mut *mut u32,
    pub(super) parent: *mut i16,
    pub(super) ngroups: i16,
    pub(super) _pad: [u8; 6],
    pub(super) groups: *mut i16,
    pub(super) child_off: *mut i16,
    pub(super) children: *mut i16,
    pub(super) estart: *mut *mut u32,
    pub(super) nelem: *mut u32,
}

/* ---- Absorb / Horizon / DV / Col-Delta Orchestration ---- */

pub(crate) unsafe fn sift_pg_xid_horizon_settled_batch(
    hz_u64: u64,
    dg: *const CScopeDvGran,
    settled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let mut hc: CXidHorizonCache = core::mem::zeroed();
                crate::r3_core_ffi::xid_cache::sift_xid_horizon_init(
                    &mut hc,
                    crate::r3_core_ffi::CFullTransactionId { value: hz_u64 },
                );
                let g = &*dg;
                let xmax = g.xmax.cast::<DvXmaxEntry>();
                for i in 0..g.ndead.max(0) as usize {
                    let settled = xmax.is_null()
                        || (*xmax.add(i)).xmax == 0
                        || crate::r3_core_ffi::xid_cache::sift_xid_horizon_status(
                            &mut hc,
                            (*xmax.add(i)).xmax,
                        ) == 1;
                    *settled_out.add(i) = settled;
                }
            },
            err,
        )
    }
}

/// Callback invoked from `sift_manifest_any_partition` (`f2_scope_pg_a.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_abs_find_cb(
    base: *mut c_void,
    entry: *const CSiftPartitionEntry,
    arg: *mut c_void,
) -> bool {
    let c = unsafe { &*(arg.cast::<AbsFindCtx>()) };
    let mut parts: *mut CSiftPartDesc = ptr::null_mut();
    let mut np = 0i32;
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(base, |eb| {
            sift_pg_manifest_read_parts(base, entry, &mut parts, &mut np, eb)
        });
        sift_f2s_phase_visit(116);
        let pid = (*entry).part_id as u32;
        for j in 0..np.max(0) as usize {
            let pj = *parts.add(j);
            for i in 0..c.n as usize {
                if *c.gens.add(i) == pj.part_gen {
                    *c.descs.add(i) = pj;
                    *c.pids.add(i) = pid;
                    *c.found.add(i) = true;
                }
            }
        }
        if !parts.is_null() {
            sift_host_free(parts.cast());
        }
    }
    false
}

pub(crate) unsafe fn sift_pg_manifest_find_part_descs(
    base: *mut c_void,
    gens: *const u64,
    ngen: u32,
    descs_out: *mut CSiftPartDesc,
    pids_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ctx = AbsFindCtx {
        gens,
        n: ngen,
        descs: descs_out,
        pids: pids_out,
        found: found_out,
    };
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = base;
    a.p[1] = (&raw mut ctx).cast();
    unsafe { pg_a(30, &mut a, err) }
}

pub(crate) unsafe fn sift_pg_dv_read_for_part(
    base: *mut c_void,
    d: *const CSiftPartDesc,
    part_id: u32,
    part: *mut c_void,
    dv_out: *mut *mut CScopeDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *dv_out = ptr::null_mut() };
    if unsafe { (*d).dv_blk == INVALID_BLOCK_NUMBER } {
        return SiftStatus::Ok;
    }
    let mut dir: *const CSiftGranuleDesc = ptr::null();
    let st = unsafe { sift_pg_w5a_part_granule_dir(base, part, &mut dir, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let ng = unsafe { (*(part.cast::<CSiftPart>())).hdr.ngranules } as usize;
    let mut grows = vec![0u16; ng.max(1)];
    for (g, slot) in grows.iter_mut().enumerate().take(ng) {
        *slot = unsafe { (*dir.add(g)).nrows };
    }
    let grows_ptr = grows.as_ptr();
    let st2 = unsafe {
        host_try_copy(
            || {
                *dv_out = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read(
                    base,
                    d.cast(),
                    part_id,
                    grows_ptr,
                )
                .cast();
            },
            err,
        )
    };
    drop(grows);
    st2
}

pub(crate) unsafe fn sift_pg_gran_counted_check(
    cells: *const SiftScopeAbsorbedCellC,
    nc: u32,
    gm: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    if nc == 0 {
        return SiftStatus::Ok;
    }
    let mut it = [0u64; 9]; // SiftColDeltaPatchIter (72 bytes)
    let st = unsafe { super::pg_cd_iter_init(&mut it, gm, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut k = 0u32;
    let mut ok = true;
    while ok {
        let mut a = F2ScopeArgs::default();
        let st2 = unsafe { super::pg_cd_iter_next(&mut it, &mut a, err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        if a.p[1].is_null() {
            break;
        }
        let attnum = a.i[0] as i16;
        if attnum == SIFT_CD_ATT_TID_REMAP {
            continue;
        }
        let row = a.u[1] as u16;
        let flags = a.u[2] as u8;
        let val = a.u[3] as i64;
        if k == nc {
            ok = false;
        } else {
            let cell = unsafe { &*cells.add(k as usize) };
            if cell.attnum != attnum || cell.row != row || cell.flags != flags || cell.val != val {
                ok = false;
            } else {
                k += 1;
            }
        }
    }
    unsafe { *ok_out = ok && k == nc };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_deltas_unread_part(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    ver: u64,
    seen_u64: u64,
    hz_u64: u64,
    bloom: u64,
    unread_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *unread_out = false;
        sift_f2s_phase_visit(117);
    }
    let mut tv: CSiftPartTailView = unsafe { core::mem::zeroed() };
    let st = unsafe {
        host_try_copy(
            || {
                crate::f2::manifest::mf_rt_tail::sift_part_tail_read(
                    rel,
                    e.cast(),
                    (&raw mut tv).cast(),
                );
            },
            err,
        )
    };
    if st != SiftStatus::Ok || !tv.has_col_delta {
        return st;
    }
    let pid = unsafe { (*e).part_id as u32 };
    let mut ha = F2ScopeArgs::default();
    ha.p[0] = rel;
    ha.p[1] = (&raw const tv).cast_mut().cast();
    ha.u[1] = u64::from(pid);
    ha.u[2] = ver;
    let st2 = unsafe { pg_b(20, &mut ha, err) };
    if st2 != SiftStatus::Ok {
        return st2;
    }
    let mut blk = ha.u[3] as u32;
    while blk != INVALID_BLOCK_NUMBER {
        // SAFETY: queries partition bloom/xid bounds via `pg_b` op 20/1.
        let pa = match unsafe {
            super::pg_b_call(
                20,
                1,
                &[rel],
                &[u64::from(pid), ver, u64::from(blk)],
                &[],
                err,
            )
        } {
            Ok(a) => a,
            Err(st3) => return st3,
        };
        let min_xid = pa.u[4];
        let max_xid = pa.u[5];
        let p_bloom = pa.u[6];
        let prev_blk = pa.u[7] as u32;
        if seen_u64 != 0 && max_xid < seen_u64 {
            break;
        }
        if (p_bloom & bloom) != 0 && min_xid < hz_u64 {
            unsafe { *unread_out = true };
            break;
        }
        blk = prev_blk;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_cd_settled_part_map(
    rel: *mut c_void,
    pe: *const CSiftPartitionEntry,
    mr_ver: u64,
    part_gen: u64,
    ng: u32,
    hz_u64: u64,
    map_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *map_out = ptr::null_mut() };
    let mut tv: CSiftPartTailView = unsafe { core::mem::zeroed() };
    let mut chain: crate::r3_tbl2_ffi::cd_compact::CSiftColDeltaChain =
        unsafe { core::mem::zeroed() };
    let mut read_ok = false;
    let st = unsafe {
        host_try_copy(
            || {
                crate::f2::manifest::mf_rt_tail::sift_part_tail_read(
                    rel,
                    pe.cast(),
                    (&raw mut tv).cast(),
                );
                if tv.has_col_delta {
                    let mut prune: crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaPrune =
                        core::mem::zeroed();
                    prune.part_gen = part_gen;
                    read_ok = crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_read_captured_chain(
                        rel,
                        pe.cast(),
                        (&raw const tv).cast(),
                        mr_ver,
                        &prune,
                        (&raw mut chain).cast(),
                    );
                }
            },
            err,
        )
    };
    if st != SiftStatus::Ok || !read_ok {
        return st;
    }
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = rel;
    a.p[1] = (&raw const chain).cast_mut().cast();
    a.u[1] = part_gen;
    a.u[2] = u64::from(ng);
    a.u[3] = hz_u64;
    let st2 = unsafe { pg_b(20, &mut a, err) };
    unsafe { *map_out = a.p[2] };
    st2
}

pub(crate) unsafe fn sift_pg_cd_gran_cells(
    map: *const c_void,
    g: u32,
    cells_out: *mut *mut SiftScopeAbsorbedCellC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *cells_out = ptr::null_mut();
        *n_out = 0;
    }
    let mut it = [0u64; 9];
    let st = unsafe {
        host_try_copy(
            || {
                let gm = crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map(
                    map.cast(),
                    g,
                );
                crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_all(
                    it.as_mut_ptr().cast(),
                    gm,
                );
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut tmp = Vec::<SiftScopeAbsorbedCellC>::new();
    while let Some(a) = match unsafe { next_non_remap_patch(&mut it, err) } {
        Ok(v) => v,
        Err(st) => return st,
    } {
        tmp.push(SiftScopeAbsorbedCellC {
            granule: g,
            row: a.u[1] as u16,
            attnum: a.i[0] as i16,
            flags: a.u[2] as u8,
            pad: [0; 7],
            val: a.u[3] as i64,
        });
    }
    unsafe { super::pg_copy_slice_out(&tmp, cells_out, n_out, err) }
}

unsafe fn next_non_remap_patch(
    it: &mut [u64; 9],
    err: *mut SiftErrBuf,
) -> Result<Option<F2ScopeArgs>, SiftStatus> {
    loop {
        let mut a = F2ScopeArgs::default();
        let st = unsafe { super::pg_cd_iter_next(it, &mut a, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if a.p[1].is_null() {
            return Ok(None);
        }
        if a.i[0] as i16 != SIFT_CD_ATT_TID_REMAP {
            return Ok(Some(a));
        }
    }
}

pub(crate) unsafe fn sift_pg_pair_edits_count(
    rel: *mut c_void,
    ord: i32,
    m: *const c_void,
    snap: *mut c_void,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *n_out = u32::MAX };
    let spec = unsafe { sift_pg_scope_spec_at(rel, ord) };
    let nj = unsafe { sift_pg_scope_njournals(spec.cast()) }.clamp(0, 3) as usize;
    let mut stamp = [[0u8; 24]; 3];
    let meta = unsafe { &*m.cast::<crate::f2::cube::abi::SiftScopeMetaC>() };
    for j in 0..nj {
        stamp[j] = meta.hdr.stamps[j];
    }
    let mut va = F2ScopeArgs::default();
    va.u[0] = 9;
    va.p[0] = rel;
    va.p[1] = stamp.as_ptr().cast_mut().cast();
    va.p[2] = snap;
    va.i[0] = i64::from(ord);
    let st = unsafe { pg_b(2, &mut va, err) };
    if st != SiftStatus::Ok || va.i[1] != 0 {
        return st;
    }
    let mut ch: super::super::twohop_rt::CConnKeysFull = unsafe { core::mem::zeroed() };
    let mut ca = F2ScopeArgs::default();
    ca.u[0] = 10;
    ca.p[0] = rel;
    ca.p[1] = stamp.as_ptr().cast_mut().cast();
    ca.p[2] = snap;
    ca.p[5] = (&raw mut ch).cast();
    ca.i[0] = i64::from(ord);
    ca.u[1] = 2048; // SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS
    let st2 = unsafe { pg_b(2, &mut ca, err) };
    if st2 == SiftStatus::Ok && ca.i[1] == 0 {
        unsafe { *n_out = ch.n };
    }
    st2
}

pub(crate) unsafe fn sift_pg_replace_gran_patches(
    gm: *const c_void,
    patts_out: *mut *mut i16,
    prows_out: *mut *mut u32,
    npat_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut it = [0u64; 9];
    let st = unsafe { super::pg_cd_iter_init(&mut it, gm, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut atts = Vec::<i16>::with_capacity(32);
    let mut rows = Vec::<u32>::with_capacity(32);
    loop {
        let mut a = F2ScopeArgs::default();
        let st2 = unsafe { super::pg_cd_iter_next(&mut it, &mut a, err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        if a.p[1].is_null() {
            break;
        }
        atts.push(a.i[0] as i16);
        rows.push(a.u[1] as u32);
    }
    unsafe { super::pg_alloc_pair_copy(&atts, &rows, patts_out, prows_out, npat_out, err) }
}

#[allow(unused_imports)]
pub(crate) use super::abs_ops_2::*;
#[allow(unused_imports)]
pub(crate) use super::abs_ops_3::*;
