//! Parallel scope-member worker & coordinator runner (`sift_agg_scope_member_key`,
//! `sift_agg_par_shareable`, `sift_rs_pwt_scope_worker`, `sift_agg_par_run`)
//! (replaces Part 2 of `src/host_pg/agg_exec_par_node.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::par::dsm::sift_agg_par_dsm_block;
use crate::agg::exec::unnest::tail::sift_rs_par_accum_worker_to_scan_stats;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::guard::run_ffi;
use crate::r3_apv_ffi::par_coord::sift_rs_par_scope_mergeable;

use crate::agg::exec::abi::{
    par::{
        CSiftAggParDsmHdr, CSiftAggParEngine, CSiftAggParRun, PG_TC_CMP_PROC_FINFO,
        PG_TC_HASH_PROC_FINFO, SAGG_P_TWO_STAGE, SAGG_S_DONE, SIFT_PAR_ITEMS_MIN,
        SIFT_PAR_MIN_GRANULES_PER_W,
    },
    win_topn::{CSiftAggScanSrc, CSiftScopeMemberWeight, CSiftScopeWeights},
};
use crate::agg::exec::par::exec::{
    sift_agg_par_export, sift_agg_par_finish_stages, sift_agg_par_run_end, sift_agg_par_run_new,
    sift_agg_par_scan,
};
use crate::agg::exec::par::fold::{
    sift_agg_par_engine_end, sift_agg_par_engine_make, sift_agg_par_local_cap,
    sift_agg_par_merge_group,
};
use crate::agg::exec::par::node::{
    sift_agg_par_node_begin, sift_agg_par_node_end, sift_agg_par_node_estimate_planned,
    sift_agg_par_node_initialize, sift_agg_par_node_list_units,
};
use crate::agg::exec::par::radix::{sift_par_worker_attach_custom, sift_radix_local_new_raw};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::pg_leaves::{
        CreateParallelContext, DestroyParallelContext, EnterParallelMode, EstimateSnapshotSpace,
        ExitParallelMode, InitializeParallelDSM, InstrStartParallelQuery, LaunchParallelWorkers,
        RegisterSnapshot, RestoreSnapshot, SerializeSnapshot, WaitForParallelWorkersToAttach,
        WaitForParallelWorkersToFinish, agg_exact_float, c_try, datumEstimateSpace, datumGetSize,
        datumRestore, datumSerialize, fast, index_open, invariant_check, is_parallel_worker,
        list_len, list_nth_ptr, mcxt_alloc_huge, mcxt_cur, mcxt_switch, nodeToString, p_u64,
        palloc, par_worker_num, pg_op, pwt_pg_entry, shm_toc_allocate, shm_toc_insert,
        shm_toc_lookup, sift_parallel_scan, stringToNode, table_open, u64_p,
    },
    agg_core::plan::qual_exports::sift_agg_qual_scankeys,
    ile::host_spec::{sift_agg_spec_pack, sift_agg_spec_unpack},
    pg::externs::{
        UnregisterSnapshot, index_close, max_parallel_workers, max_parallel_workers_per_gather,
        parallel_leader_participation, table_close,
    },
    r3_apv_ffi::{core_a::datum::sift_agg_key_generic, s1_exports::sift_agg_pgexpr_exec},
    sys::crt::host::{
        misc_host::sift_parallel_check_build, runtime_ext::sift_mem_allocset_create,
        store_host::sift_store_ops_require,
    },
};

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[repr(C)]
struct ScopeInHdr {
    member_col: i16,
    spec: [c_char; 0],
}

#[repr(C)]
struct ScopeWtsHdr {
    col: CSiftAggCol,
    mask: u32,
    typlen: i16,
    byval: bool,
    _pad: u8,
    entries: [CSiftScopeMemberWeight; 0],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_member_key(k: *mut c_void, col: i16, m: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let _ = pg_op(9, &[p_u64(k), col as i64 as u64, p_u64(m)])?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_shareable(sp: *const CSiftAggSpec) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let s = &*sp;
            if !s.ext.is_null()
                || s.tid_range
                || s.constant_groups
                || c_try(|| sift_agg_pgexpr_exec(s.vqual))?
                || c_try(|| sift_agg_pgexpr_exec(s.filter))?
            {
                return Ok(false);
            }
            let npg = list_len(s.pgexpr);
            for i in 0..npg {
                let it = list_nth_ptr(s.pgexpr, i);
                let first = list_nth_ptr(it, 0);
                if c_try(|| sift_agg_pgexpr_exec(first))? {
                    return Ok(false);
                }
            }
            for k in 0..(s.nkeys as usize) {
                if sift_agg_key_generic(sp, s.key.add(k)) {
                    return Ok(false);
                }
            }
            for j in 0..(s.naggs as usize) {
                let a = &*s.agg.add(j);
                if !sift_rs_par_scope_mergeable(
                    a.kind,
                    crate::agg::exec::common::agg_class_of_oid(a.arg.typid),
                    agg_exact_float(),
                ) {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}

unsafe fn wts_size(w: *const CSiftScopeWeights) -> Result<usize, SiftError> {
    // SAFETY: computes DSM space required for `ScopeWtsHdr` + variable-length entries.
    unsafe {
        let n = ((*w).mask as usize) + 1;
        let mut b = offset_of!(ScopeWtsHdr, entries) + n * size_of::<CSiftScopeMemberWeight>();
        if !(*w).byval {
            for i in 0..n {
                let e = &*(*w).entries.add(i);
                if e.count != 0 {
                    let tl = i32::from((*w).typlen);
                    let sz = c_try(|| datumGetSize(e.member, false, tl))?;
                    b += maxalign(sz);
                }
            }
        }
        Ok(b)
    }
}

unsafe fn rtk_size(rt: *mut c_void, nrt: i32) -> Result<usize, SiftError> {
    // SAFETY: computes DSM space required for serialized runtime scan keys.
    unsafe {
        let mut b = size_of::<i32>();
        for i in 0..nrt {
            let r = pg_op(10, &[p_u64(rt), i as u64, 0])?;
            let arg = r[0];
            let isnull = r[1] != 0;
            let bv = r[2] != 0;
            let tl = r[3] as i64 as i32;
            b += c_try(|| datumEstimateSpace(arg, isnull, bv, tl))?;
        }
        Ok(b)
    }
}

unsafe extern "C" fn scope_relief_cb(a: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let r = a.cast::<CSiftAggParRun>();
            let load_fn = (*(*r).eng).local_load.unwrap_or_else(|| unreachable!());
            let loc = (*r).local;
            if c_try(|| load_fn(loc))? >= sift_agg_par_local_cap((*(*r).eng).env, (*r).export_cap) {
                c_try(|| sift_agg_par_export(r))?;
            }
            Ok(())
        });
    }
}

unsafe fn scope_fold(r: *mut CSiftAggParRun, pid: i32) -> Result<(), SiftError> {
    // SAFETY: runs participant scan + export + finish stages for scope worker/leader.
    unsafe {
        (*r).pid = pid;
        let scan_new = (*(*r).eng).scan_new.unwrap_or_else(|| unreachable!());
        let env = (*(*r).eng).env;
        (*r).local = c_try(|| scan_new(env))?;
        let c = (*r).coord;
        (*r).rl = c_try(|| sift_radix_local_new_raw(c))?.cast();
        c_try(|| {
            sift_agg_par_scan(r, scope_relief_cb);
            sift_agg_par_export(r);
            sift_agg_par_finish_stages(r);
        })?;
        (*r).stage = SAGG_S_DONE;
    }
    Ok(())
}

/// Rust entrypoint for `PGDLLEXPORT void sift_agg_scope_worker(dsm_segment *, shm_toc *)`.
///
/// # Safety
/// `seg`, `toc`, and `err` must be valid PG parallel worker arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_scope_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi` with all PG calls under `c_try`/`pg_op`.
    unsafe {
        run_ffi(err, || {
            c_try(|| sift_parallel_check_build())?;
            let inp = c_try(|| shm_toc_lookup(toc, 2, false))?.cast::<ScopeInHdr>();
            let us = c_try(|| shm_toc_lookup(toc, 5, false))?;
            let mem = c_try(|| shm_toc_lookup(toc, 3, true))?;
            let wt = c_try(|| shm_toc_lookup(toc, 6, true))?.cast::<ScopeWtsHdr>();
            let hdr_raw = c_try(|| shm_toc_lookup(toc, 1, false))?;
            let hdr = sift_agg_par_dsm_block(hdr_raw).cast::<CSiftAggParDsmHdr>();
            let snap_raw = c_try(|| shm_toc_lookup(toc, 4, false))?;
            let snap = c_try(|| RegisterSnapshot(RestoreSnapshot(snap_raw.cast())))?;
            let spec_str = inp.cast::<c_char>().add(offset_of!(ScopeInHdr, spec));
            let sp = c_try(|| sift_agg_spec_unpack(stringToNode(spec_str), ptr::null_mut()))?;
            if !wt.is_null() {
                let n = ((*wt).mask as usize) + 1;
                let w = palloc(size_of::<CSiftScopeWeights>())?.cast::<CSiftScopeWeights>();
                let entries_ptr = wt
                    .cast::<u8>()
                    .add(offset_of!(ScopeWtsHdr, entries))
                    .cast::<CSiftScopeMemberWeight>();
                *w = CSiftScopeWeights {
                    col: (*wt).col,
                    _pad0: [0; 4],
                    cmp: ptr::null(),
                    hash: ptr::null(),
                    entries: entries_ptr,
                    mask: (*wt).mask,
                    typlen: (*wt).typlen,
                    byval: (*wt).byval,
                    _pad1: [0; 17],
                };
                if !(*wt).byval {
                    let tc = pg_op(
                        4,
                        &[
                            u64::from((*wt).col.typid),
                            (PG_TC_CMP_PROC_FINFO | PG_TC_HASH_PROC_FINFO) as u64,
                            0,
                            0,
                            0,
                        ],
                    )?;
                    (*w).cmp = u64_p(tc[4]);
                    (*w).hash = u64_p(tc[5]);
                    let by = entries_ptr.add(n).cast::<u8>();
                    let copy_entries = mcxt_alloc_huge(
                        mcxt_cur(),
                        n * size_of::<CSiftScopeMemberWeight>(),
                        false,
                    )?
                    .cast::<CSiftScopeMemberWeight>();
                    for i in 0..n {
                        let src_e = &*entries_ptr.add(i);
                        *copy_entries.add(i) = CSiftScopeMemberWeight {
                            member: if src_e.count != 0 {
                                p_u64(by.add(src_e.member as usize))
                            } else {
                                0
                            },
                            count: src_e.count,
                            _pad: 0,
                        };
                    }
                    (*w).entries = copy_entries;
                }
                (*sp).scope_weights = w.cast();
            }
            let idx = c_try(|| index_open((*sp).relid, 1))?;
            let mut rinfo = [0u64; 4];
            fast(21, p_u64(idx), p_u64(rinfo.as_mut_ptr()), 0);
            let heap = c_try(|| table_open(rinfo[0] as u32, 1))?;
            let ops = c_try(|| sift_store_ops_require((*sp).relid, false))?
                .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
            let mut src: CSiftAggScanSrc = core::mem::zeroed();
            src.spec = sp;
            src.heap = heap;
            src.index = idx;
            src.ops = ops.cast();
            c_try(|| {
                sift_agg_qual_scankeys(
                    ptr::null_mut(),
                    (*sp).jsonqual,
                    idx,
                    (*sp).indexqual,
                    1,
                    &raw mut src.keys,
                    &raw mut src.nkeys,
                    &raw mut src.rtkeys,
                    &raw mut src.nrt,
                );
            })?;
            let mut p = c_try(|| shm_toc_lookup(toc, 7, false))?.cast::<c_char>();
            let mut n = 0i32;
            ptr::copy_nonoverlapping(p.cast::<u8>(), (&raw mut n).cast(), 4);
            p = p.add(4);
            invariant_check(
                n == src.nrt,
                &format!(
                    "a scope worker built {} runtime keys where the leader evaluated {}",
                    src.nrt, n
                ),
            )?;
            for i in 0..src.nrt {
                let mut nl = false;
                let d = c_try(|| datumRestore(&raw mut p, &raw mut nl))?;
                let _ = pg_op(10, &[p_u64(src.rtkeys), i as u64, 1, d, u64::from(nl)])?;
            }
            if !mem.is_null() {
                let k_off = (src.nkeys as usize) * 72;
                let kptr = src.keys.cast::<u8>().add(k_off).cast::<c_void>();
                src.nkeys += 1;
                let _ = pg_op(
                    9,
                    &[p_u64(kptr), i64::from((*inp).member_col) as u64, p_u64(mem)],
                )?;
            }
            let coord = (*hdr).coord();
            c_try(|| sift_par_worker_attach_custom(coord, seg))?;
            let mut eng: CSiftAggParEngine = core::mem::zeroed();
            let cur_cx = mcxt_cur();
            c_try(|| {
                sift_agg_par_engine_make(
                    &raw mut eng,
                    sp,
                    cur_cx,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    hdr,
                    &raw const src,
                    ptr::null_mut(),
                    snap,
                );
            })?;
            let r = c_try(|| sift_agg_par_run_new(hdr, &raw const eng, ptr::null_mut()))?;
            c_try(|| InstrStartParallelQuery())?;
            scope_fold(r, par_worker_num() + 1)?;
            c_try(|| {
                sift_agg_par_run_end(r);
                sift_agg_par_engine_end(&raw mut eng);
            })?;
            let _ = pg_op(3, &[3, p_u64(us)])?;
            c_try(|| {
                table_close(heap, 1);
                index_close(idx, 1);
                UnregisterSnapshot(snap);
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_run(
    src: *const CSiftAggScanSrc,
    group: *mut CSiftAggGroup,
    members: *mut c_void,
    mcol: i16,
    snap: *mut c_void,
    stats: *mut CSiftAggScanStats,
    why: *mut *const c_char,
) -> c_int {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mw = max_parallel_workers_per_gather.min(max_parallel_workers);
            *why = ptr::null();
            if mw <= 0 {
                return Ok(0);
            }
            if !sift_parallel_scan {
                *why = c"sift.parallel_scan is off".as_ptr();
                return Ok(0);
            }
            if (*(*src).ops).par.is_null() {
                *why = c"its format has no parallel scan".as_ptr();
                return Ok(0);
            }
            if is_parallel_worker() {
                *why = c"it runs in a parallel worker".as_ptr();
                return Ok(0);
            }
            if fast(11, p_u64(snap), 0, 0) == 0 {
                *why = c"its snapshot is no MVCC snapshot".as_ptr();
                return Ok(0);
            }
            if !sift_agg_par_shareable((*src).spec) {
                *why = c"an aggregate, a group key or an expression it computes has no merge of the partial states of workers".as_ptr();
                return Ok(0);
            }
            let cx = c_try(|| {
                sift_mem_allocset_create(mcxt_cur().cast(), c"sift parallel scope scan".as_ptr())
            })?;
            let old = mcxt_switch(cx.cast());
            let mut launched = 0i32;
            let run_res = (|| -> Result<(), SiftError> {
                let sp = palloc(size_of::<CSiftAggSpec>())?.cast::<CSiftAggSpec>();
                *sp = *(*src).spec;
                (*sp).par_strategy = SAGG_P_TWO_STAGE as i32;
                let mut source = *src;
                source.spec = sp;
                let pn = c_try(|| {
                    sift_agg_par_node_begin(
                        sp,
                        ptr::null_mut(),
                        &raw const source,
                        1,
                        ptr::null_mut(),
                        snap,
                        cx.cast(),
                        ptr::null_mut(),
                    )
                })?;
                let gr = c_try(|| sift_agg_par_node_list_units(pn))?;
                if gr < SIFT_PAR_ITEMS_MIN {
                    *why = c"it reads too few granules to share with workers".as_ptr();
                    return Ok(());
                }
                let nw = (mw as u64).min(gr / SIFT_PAR_MIN_GRANULES_PER_W) as i32;
                c_try(|| EnterParallelMode())?;
                let pcxt = c_try(|| {
                    CreateParallelContext(
                        c"pg_sift".as_ptr(),
                        c"sift_agg_scope_worker".as_ptr(),
                        nw,
                    )
                })?;
                let inner = (|| -> Result<(), SiftError> {
                    let ss = c_try(|| nodeToString(sift_agg_spec_pack((*pn).spec)))?;
                    let sl = CStr::from_ptr(ss).to_bytes_with_nul().len();
                    let rs = c_try(|| sift_agg_par_node_estimate_planned(pn, pcxt))?;
                    let mut pinfo = [0u64; 4];
                    fast(22, p_u64(pcxt), p_u64(pinfo.as_mut_ptr()), 0);
                    let usage_sz = pg_op(3, &[2, 0])?[0] as usize;
                    let ub = (pinfo[0] as usize) * usage_sz;
                    let wt = (*(*src).spec).scope_weights.cast::<CSiftScopeWeights>();
                    let rtk_sz = rtk_size((*(*pn).sources).rtkeys, (*(*pn).sources).nrt)?;
                    let snap_sz = c_try(|| EstimateSnapshotSpace((*pn).snap))?;
                    let _ = pg_op(3, &[0, p_u64(pcxt), rs as u64])?;
                    let _ = pg_op(
                        3,
                        &[0, p_u64(pcxt), (offset_of!(ScopeInHdr, spec) + sl) as u64],
                    )?;
                    let _ = pg_op(3, &[0, p_u64(pcxt), rtk_sz as u64])?;
                    if !members.is_null() {
                        let msz = fast(12, p_u64(members), 0, 0);
                        let _ = pg_op(3, &[0, p_u64(pcxt), msz])?;
                    }
                    if !wt.is_null() {
                        let wsz = wts_size(wt)?;
                        let _ = pg_op(3, &[0, p_u64(pcxt), wsz as u64])?;
                    }
                    let _ = pg_op(3, &[0, p_u64(pcxt), snap_sz as u64])?;
                    let _ = pg_op(3, &[0, p_u64(pcxt), ub as u64])?;
                    let nkeys = 5 + i32::from(!members.is_null()) + i32::from(!wt.is_null());
                    let _ = pg_op(3, &[1, p_u64(pcxt), nkeys as u64])?;
                    c_try(|| InitializeParallelDSM(pcxt))?;
                    fast(22, p_u64(pcxt), p_u64(pinfo.as_mut_ptr()), 0);
                    let seg: *mut c_void = u64_p(pinfo[2]);
                    let toc: *mut c_void = u64_p(pinfo[3]);
                    if !seg.is_null() {
                        let si =
                            c_try(|| shm_toc_allocate(toc, offset_of!(ScopeInHdr, spec) + sl))?
                                .cast::<ScopeInHdr>();
                        let rt = c_try(|| shm_toc_allocate(toc, rtk_sz))?.cast::<c_char>();
                        let sn = c_try(|| shm_toc_allocate(toc, snap_sz))?.cast::<c_char>();
                        let ch = c_try(|| shm_toc_allocate(toc, rs))?;
                        let us = c_try(|| shm_toc_allocate(toc, ub))?;
                        (*si).member_col = mcol;
                        ptr::copy_nonoverlapping(
                            ss.cast::<u8>(),
                            si.cast::<u8>().add(offset_of!(ScopeInHdr, spec)),
                            sl,
                        );
                        c_try(|| shm_toc_insert(toc, 2, si.cast()))?;
                        let mut o = rt;
                        let nrt = (*(*pn).sources).nrt;
                        ptr::copy_nonoverlapping((&raw const nrt).cast::<u8>(), o.cast(), 4);
                        o = o.add(4);
                        for i in 0..nrt {
                            let r = pg_op(10, &[p_u64((*(*pn).sources).rtkeys), i as u64, 0])?;
                            c_try(|| {
                                datumSerialize(
                                    r[0],
                                    r[1] != 0,
                                    r[2] != 0,
                                    r[3] as i64 as i32,
                                    &raw mut o,
                                );
                            })?;
                        }
                        c_try(|| shm_toc_insert(toc, 7, rt.cast()))?;
                        if !members.is_null() {
                            let msz = fast(12, p_u64(members), 0, 0) as usize;
                            let mp = c_try(|| shm_toc_allocate(toc, msz))?;
                            ptr::copy_nonoverlapping(members.cast::<u8>(), mp.cast(), msz);
                            c_try(|| shm_toc_insert(toc, 3, mp))?;
                        }
                        if !wt.is_null() {
                            let n = ((*wt).mask as usize) + 1;
                            let wsz = wts_size(wt)?;
                            let sh = c_try(|| shm_toc_allocate(toc, wsz))?.cast::<ScopeWtsHdr>();
                            (*sh).col = (*wt).col;
                            (*sh).mask = (*wt).mask;
                            (*sh).byval = (*wt).byval;
                            (*sh).typlen = (*wt).typlen;
                            let sh_entries = sh
                                .cast::<u8>()
                                .add(offset_of!(ScopeWtsHdr, entries))
                                .cast::<CSiftScopeMemberWeight>();
                            ptr::copy_nonoverlapping((*wt).entries, sh_entries, n);
                            let by = sh_entries.add(n).cast::<u8>();
                            let mut off = 0usize;
                            if !(*wt).byval {
                                for i in 0..n {
                                    let e = &*(*wt).entries.add(i);
                                    if e.count != 0 {
                                        let tl = i32::from((*wt).typlen);
                                        let sz = c_try(|| datumGetSize(e.member, false, tl))?;
                                        ptr::copy_nonoverlapping(
                                            e.member as usize as *const u8,
                                            by.add(off),
                                            sz,
                                        );
                                        (*sh_entries.add(i)).member = off as u64;
                                        off += maxalign(sz);
                                    }
                                }
                            }
                            c_try(|| shm_toc_insert(toc, 6, sh.cast()))?;
                        }
                        c_try(|| {
                            SerializeSnapshot((*pn).snap, sn);
                            shm_toc_insert(toc, 4, sn.cast());
                            shm_toc_insert(toc, 1, ch);
                            shm_toc_insert(toc, 5, us);
                            sift_agg_par_node_initialize(pn, pcxt, ch);
                            LaunchParallelWorkers(pcxt);
                        })?;
                        fast(22, p_u64(pcxt), p_u64(pinfo.as_mut_ptr()), 0);
                        launched = pinfo[1] as i32;
                        if launched > 0 {
                            c_try(|| WaitForParallelWorkersToAttach(pcxt))?;
                            c_try(|| {
                                sift_agg_par_engine_make(
                                    &raw mut (*pn).eng,
                                    (*pn).spec,
                                    (*pn).mcx,
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    (*pn).hdr,
                                    (*pn).sources,
                                    ptr::null_mut(),
                                    (*pn).snap,
                                );
                            })?;
                            (*pn).run = c_try(|| {
                                sift_agg_par_run_new(
                                    (*pn).hdr,
                                    &raw const (*pn).eng,
                                    ptr::null_mut(),
                                )
                            })?;
                            if parallel_leader_participation {
                                scope_fold((*pn).run, 0)?;
                            }
                            c_try(|| {
                                WaitForParallelWorkersToFinish(pcxt);
                                sift_agg_par_merge_group((*pn).run, group);
                                sift_agg_par_node_end(pn);
                            })?;
                            for i in 0..=launched {
                                sift_rs_par_accum_worker_to_scan_stats(
                                    stats,
                                    (*(*pn).hdr).stats(i),
                                );
                                if i > 0 {
                                    let _ = pg_op(3, &[4, p_u64(us), (i - 1) as u64])?;
                                }
                            }
                        }
                    }
                    *why = if launched == 0 {
                        c"no background worker was free to launch".as_ptr()
                    } else {
                        ptr::null()
                    };
                    Ok(())
                })();
                let _ = c_try(|| {
                    DestroyParallelContext(pcxt);
                    ExitParallelMode();
                });
                inner
            })();
            mcxt_switch(old);
            c_try(|| MemoryContextDelete(cx.cast()))?;
            run_res?;
            Ok(launched)
        })
    }
}
