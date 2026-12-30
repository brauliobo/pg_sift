use crate::abi::par::{
    CSiftAggParDsmHdr, CSiftAggParEngine, CSiftAggParRun, PG_TC_CMP_PROC_FINFO,
    PG_TC_HASH_PROC_FINFO, SAGG_P_TWO_STAGE, SAGG_S_DONE, SIFT_PAR_ITEMS_MIN,
    SIFT_PAR_MIN_GRANULES_PER_W,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    CreateParallelContext, DestroyParallelContext, EnterParallelMode, EstimateSnapshotSpace,
    ExitParallelMode, InitializeParallelDSM, InstrStartParallelQuery, LaunchParallelWorkers,
    RegisterSnapshot, RestoreSnapshot, SerializeSnapshot, WaitForParallelWorkersToAttach,
    WaitForParallelWorkersToFinish, agg_exact_float, c_try, datumEstimateSpace, datumGetSize,
    datumRestore, datumSerialize, fast_mvcc, fast_relation, fast_size, fast_workers, index_open,
    invariant_check, is_parallel_worker, list_iter_ptr, list_nth_ptr, mcxt_alloc_huge, mcxt_cur,
    nodeToString, p_u64, palloc, par_worker_num, pwt_key_read, pwt_pg_entry, pwt_type,
    shm_toc_allocate, shm_toc_insert, shm_toc_lookup, sift_parallel_scan, sift_pwt_accum,
    sift_pwt_chunk, sift_pwt_end, sift_pwt_key_set, sift_pwt_keys, sift_pwt_search,
    sift_pwt_usage_size, string_to_node_try, table_open, u64_p,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::{CSiftAggScanSrc, CSiftScopeMemberWeight, CSiftScopeWeights};
use crate::group::abi::CSiftAggGroup;
use crate::guard::run_ffi;
use crate::host::sift_rs_par_scope_mergeable;
use crate::host::{
    sift_agg_key_generic, sift_agg_pgexpr_exec, sift_agg_qual_scankeys, sift_agg_spec_pack,
    sift_agg_spec_unpack, sift_mem_allocset_create, sift_parallel_check_build,
    sift_store_ops_require,
};
use crate::par::dsm::sift_agg_par_dsm_block;
use crate::par::exec::{
    sift_agg_par_export, sift_agg_par_finish_stages, sift_agg_par_run_end, sift_agg_par_run_new,
    sift_agg_par_scan,
};
use crate::par::fold::{
    sift_agg_par_engine_end, sift_agg_par_engine_make, sift_agg_par_local_cap,
    sift_agg_par_merge_group,
};
use crate::par::node::{
    sift_agg_par_node_begin, sift_agg_par_node_end, sift_agg_par_node_estimate_planned,
    sift_agg_par_node_initialize, sift_agg_par_node_list_units,
};
use crate::par::radix::{sift_par_worker_attach_custom, sift_radix_local_new_raw};
use crate::pg::externs::{
    UnregisterSnapshot, index_close, max_parallel_workers, max_parallel_workers_per_gather,
    parallel_leader_participation, table_close,
};
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::unnest::tail::sift_rs_par_accum_worker_to_scan_stats;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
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
pub unsafe fn sift_agg_scope_member_key(k: *mut u8, col: i16, m: *mut u8) {
    unsafe { sift_pwt_search(k.cast(), i32::from(col), m.cast()) };
}
pub unsafe extern "C" fn sift_agg_par_shareable(sp: *const CSiftAggSpec) -> bool {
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
            for it in list_iter_ptr::<u8>(s.pgexpr.cast()) {
                let first = list_nth_ptr(it.cast(), 0);
                if c_try(|| sift_agg_pgexpr_exec(first.cast_const().cast()))? {
                    return Ok(false);
                }
            }
            for k in opt_slice(s.key, s.nkeys.max(0) as usize) {
                if sift_agg_key_generic(sp, k) {
                    return Ok(false);
                }
            }
            for a in opt_slice(s.agg, s.naggs.max(0) as usize) {
                if !sift_rs_par_scope_mergeable(
                    a.kind,
                    crate::common::agg_class_of_oid(a.arg.typid),
                    agg_exact_float(),
                ) {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
fn wts_size(w: &CSiftScopeWeights) -> Result<usize, SiftError> {
    unsafe {
        let n = (w.mask as usize) + 1;
        let mut b = offset_of!(ScopeWtsHdr, entries) + n * size_of::<CSiftScopeMemberWeight>();
        if !w.byval {
            for e in opt_slice(w.entries, n) {
                if e.count != 0 {
                    let tl = i32::from(w.typlen);
                    let sz = c_try(|| datumGetSize(e.member, false, tl))?;
                    b += maxalign(sz);
                }
            }
        }
        Ok(b)
    }
}
unsafe fn rtk_size(rt: *mut u8, nrt: i32) -> Result<usize, SiftError> {
    unsafe {
        let mut b = size_of::<i32>();
        for i in 0..nrt {
            let r = pwt_key_read(rt.cast(), i)?;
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
    unsafe {
        pwt_pg_entry(|| {
            let r_ptr = a.cast::<CSiftAggParRun>();
            let r = &*r_ptr;
            let eng = &*r.eng;
            let load_fn = sift_pg_base::guard::require_cb(eng.local_load, "local_load")?;
            if c_try(|| load_fn(r.local))? >= sift_agg_par_local_cap(eng.env.cast(), r.export_cap) {
                c_try(|| sift_agg_par_export(r_ptr))?;
            }
            Ok(())
        });
    }
}
unsafe fn scope_fold(r: *mut CSiftAggParRun, pid: i32) -> Result<(), SiftError> {
    unsafe {
        (*r).pid = pid;
        let eng = &*(*r).eng;
        let scan_new = sift_pg_base::guard::require_cb(eng.scan_new, "scan_new")?;
        (*r).local = c_try(|| scan_new(eng.env))?;
        (*r).rl = c_try(|| sift_radix_local_new_raw((*r).coord))?.cast();
        c_try(|| {
            sift_agg_par_scan(r, scope_relief_cb);
            sift_agg_par_export(r);
            sift_agg_par_finish_stages(r);
        })?;
        (*r).stage = SAGG_S_DONE;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_rs_pwt_scope_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
            let snap = c_try(|| RegisterSnapshot(RestoreSnapshot(snap_raw.cast()).cast()))?;
            let spec_str = inp.cast::<c_char>().add(offset_of!(ScopeInHdr, spec));
            let spec_node = string_to_node_try(spec_str)?;
            let sp = c_try(|| sift_agg_spec_unpack(spec_node.cast(), ptr::null_mut()))?;
            let sp_r = &mut *sp;
            if let Some(wt_r) = wt.as_ref() {
                let n = (wt_r.mask as usize) + 1;
                let w = &mut *palloc(size_of::<CSiftScopeWeights>())?.cast::<CSiftScopeWeights>();
                let entries_ptr = wt
                    .byte_add(offset_of!(ScopeWtsHdr, entries))
                    .cast::<CSiftScopeMemberWeight>();
                *w = CSiftScopeWeights {
                    col: wt_r.col,
                    cmp: ptr::null_mut(),
                    hash: ptr::null_mut(),
                    entries: entries_ptr,
                    mask: wt_r.mask,
                    typlen: wt_r.typlen,
                    byval: wt_r.byval,
                    sorted: ptr::null(),
                    nsorted: 0,
                };
                if !wt_r.byval {
                    let tc = pwt_type(
                        wt_r.col.typid,
                        PG_TC_CMP_PROC_FINFO | PG_TC_HASH_PROC_FINFO,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        false,
                    )?;
                    w.cmp = u64_p(tc[4]);
                    w.hash = u64_p(tc[5]);
                    let by = entries_ptr.add(n).cast::<u8>();
                    let copy_entries = mcxt_alloc_huge(
                        mcxt_cur(),
                        n * size_of::<CSiftScopeMemberWeight>(),
                        false,
                    )?
                    .cast::<CSiftScopeMemberWeight>();
                    for (dst, src_e) in opt_slice_mut(copy_entries, n)
                        .iter_mut()
                        .zip(opt_slice(entries_ptr, n))
                    {
                        *dst = CSiftScopeMemberWeight {
                            member: if src_e.count != 0 {
                                p_u64(by.add(src_e.member as usize))
                            } else {
                                0
                            },
                            count: src_e.count,
                            _pad: 0,
                        };
                    }
                    w.entries = copy_entries;
                }
                sp_r.scope_weights = ptr::from_mut(w).cast();
            }
            let lock = sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw();
            let (relid, jsonqual, indexqual) = (sp_r.relid, sp_r.jsonqual, sp_r.indexqual);
            let idx = c_try(|| index_open(relid, lock))?;
            let mut rinfo = [0u64; 4];
            fast_relation(opaque(idx), opaque(rinfo.as_mut_ptr()));
            let heap = c_try(|| table_open(rinfo[0] as u32, lock))?;
            let ops = c_try(|| sift_store_ops_require(relid, false))?
                .cast::<crate::abi::win_topn::CSiftStoreOps>();
            let mut src = CSiftAggScanSrc::default();
            src.spec = sp;
            src.heap = heap;
            src.index = idx;
            src.ops = ops;
            c_try(|| {
                sift_agg_qual_scankeys(
                    ptr::null_mut(),
                    jsonqual.cast(),
                    idx,
                    indexqual.cast(),
                    1,
                    &raw mut src.keys,
                    &raw mut src.nkeys,
                    &raw mut src.rtkeys,
                    &raw mut src.nrt,
                );
            })?;
            let mut p = c_try(|| shm_toc_lookup(toc, 7, false))?.cast::<c_char>();
            let mut n = 0i32;
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), (&raw mut n).cast(), 4);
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
                sift_pwt_key_set(src.rtkeys.cast(), i, d, nl);
            }
            if !mem.is_null() {
                let k_off = (src.nkeys as usize) * 72;
                let kptr = src.keys.byte_add(k_off);
                src.nkeys += 1;
                sift_pwt_search(kptr.cast(), i32::from((*inp).member_col), mem.cast());
            }
            let coord = (*hdr).coord();
            c_try(|| sift_par_worker_attach_custom(coord, seg))?;
            let mut eng: CSiftAggParEngine = FromZeros::new_zeroed();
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
            sift_pwt_end(us.cast());
            c_try(|| {
                table_close(heap, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw());
                index_close(idx, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw());
                UnregisterSnapshot(snap);
            })
        })
    }
}
pub unsafe fn sift_agg_par_run(
    src: *const CSiftAggScanSrc,
    group: *mut CSiftAggGroup,
    members: *mut u8,
    mcol: i16,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
    why: *mut *const c_char,
) -> c_int {
    unsafe {
        pwt_pg_entry(|| {
            let src_r = &*src;
            let mw = max_parallel_workers_per_gather.min(max_parallel_workers);
            *why = ptr::null();
            if mw <= 0 {
                return Ok(0);
            }
            if !sift_parallel_scan {
                *why = c"sift.parallel_scan is off".as_ptr();
                return Ok(0);
            }
            if (*src_r.ops).par.is_null() {
                *why = c"its format has no parallel scan".as_ptr();
                return Ok(0);
            }
            if is_parallel_worker() {
                *why = c"it runs in a parallel worker".as_ptr();
                return Ok(0);
            }
            if fast_mvcc(opaque(snap)) == 0 {
                *why = c"its snapshot is no MVCC snapshot".as_ptr();
                return Ok(0);
            }
            if !sift_agg_par_shareable(src_r.spec) {
                *why = c"an aggregate, a group key or an expression it computes has no merge of the partial states of workers".as_ptr();
                return Ok(0);
            }
            let cx = c_try(|| {
                sift_mem_allocset_create(mcxt_cur(), c"sift parallel scope scan".as_ptr())
            })?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            let mut launched = 0i32;
            let run_res = (|| -> Result<(), SiftError> {
                let sp = palloc(size_of::<CSiftAggSpec>())?.cast::<CSiftAggSpec>();
                *sp = *src_r.spec;
                (*sp).par_strategy = SAGG_P_TWO_STAGE as i32;
                let mut source = *src_r;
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
                    let ss = c_try(|| nodeToString(sift_agg_spec_pack((*pn).spec).cast()))?;
                    let sl = sift_pg_base::cstr::cstr_bytes_with_nul(ss).len();
                    let rs = c_try(|| sift_agg_par_node_estimate_planned(pn, pcxt))?;
                    let mut pinfo = [0u64; 4];
                    fast_workers(opaque(pcxt), opaque(pinfo.as_mut_ptr()));
                    let usage_sz = sift_pwt_usage_size();
                    let ub = (pinfo[0] as usize) * usage_sz;
                    let wt = (*src_r.spec).scope_weights.cast::<CSiftScopeWeights>();
                    let psrc = &*(*pn).sources;
                    let rtk_sz = rtk_size(psrc.rtkeys.cast(), psrc.nrt)?;
                    let snap_sz = c_try(|| EstimateSnapshotSpace((*pn).snap))?;
                    c_try(|| sift_pwt_chunk(pcxt, rs))?;
                    c_try(|| sift_pwt_chunk(pcxt, offset_of!(ScopeInHdr, spec) + sl))?;
                    c_try(|| sift_pwt_chunk(pcxt, rtk_sz))?;
                    if !members.is_null() {
                        let msz = fast_size(opaque(members)) as usize;
                        c_try(|| sift_pwt_chunk(pcxt, msz))?;
                    }
                    if let Some(wt_r) = wt.as_ref() {
                        let wsz = wts_size(wt_r)?;
                        c_try(|| sift_pwt_chunk(pcxt, wsz))?;
                    }
                    c_try(|| sift_pwt_chunk(pcxt, snap_sz))?;
                    c_try(|| sift_pwt_chunk(pcxt, ub))?;
                    let nkeys = 5 + i32::from(!members.is_null()) + i32::from(!wt.is_null());
                    c_try(|| sift_pwt_keys(pcxt, nkeys))?;
                    c_try(|| InitializeParallelDSM(pcxt))?;
                    fast_workers(opaque(pcxt), opaque(pinfo.as_mut_ptr()));
                    let seg: *mut u8 = u64_p(pinfo[2]);
                    let toc: *mut u8 = u64_p(pinfo[3]);
                    if !seg.is_null() {
                        let si = c_try(|| {
                            shm_toc_allocate(toc.cast(), offset_of!(ScopeInHdr, spec) + sl)
                        })?
                        .cast::<ScopeInHdr>();
                        let rt = c_try(|| shm_toc_allocate(toc.cast(), rtk_sz))?.cast::<c_char>();
                        let sn = c_try(|| shm_toc_allocate(toc.cast(), snap_sz))?.cast::<c_char>();
                        let ch = c_try(|| shm_toc_allocate(toc.cast(), rs))?;
                        let us = c_try(|| shm_toc_allocate(toc.cast(), ub))?;
                        (*si).member_col = mcol;
                        sift_pg_base::guard::copy_opt(
                            ss.cast::<u8>(),
                            si.cast::<u8>().add(offset_of!(ScopeInHdr, spec)),
                            sl,
                        );
                        c_try(|| shm_toc_insert(toc.cast(), 2, si.cast()))?;
                        let mut o = rt;
                        let nrt = psrc.nrt;
                        sift_pg_base::guard::copy_opt((&raw const nrt).cast::<u8>(), o.cast(), 4);
                        o = o.add(4);
                        for i in 0..nrt {
                            let r = pwt_key_read(psrc.rtkeys.cast(), i)?;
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
                        c_try(|| shm_toc_insert(toc.cast(), 7, rt.cast()))?;
                        if !members.is_null() {
                            let msz = fast_size(opaque(members)) as usize;
                            let mp = c_try(|| shm_toc_allocate(toc.cast(), msz))?;
                            sift_pg_base::guard::copy_opt(members.cast::<u8>(), mp.cast(), msz);
                            c_try(|| shm_toc_insert(toc.cast(), 3, mp))?;
                        }
                        if let Some(wt_r) = wt.as_ref() {
                            let n = (wt_r.mask as usize) + 1;
                            let wsz = wts_size(wt_r)?;
                            let sh =
                                c_try(|| shm_toc_allocate(toc.cast(), wsz))?.cast::<ScopeWtsHdr>();
                            let sh_r = &mut *sh;
                            sh_r.col = wt_r.col;
                            sh_r.mask = wt_r.mask;
                            sh_r.byval = wt_r.byval;
                            sh_r.typlen = wt_r.typlen;
                            let sh_entries = sh
                                .byte_add(offset_of!(ScopeWtsHdr, entries))
                                .cast::<CSiftScopeMemberWeight>();
                            sift_pg_base::guard::copy_opt(wt_r.entries, sh_entries, n);
                            let by = sh_entries.add(n).cast::<u8>();
                            let mut off = 0usize;
                            if !wt_r.byval {
                                for (dst_e, e) in opt_slice_mut(sh_entries, n)
                                    .iter_mut()
                                    .zip(opt_slice(wt_r.entries, n))
                                {
                                    if e.count != 0 {
                                        let tl = i32::from(wt_r.typlen);
                                        let sz = c_try(|| datumGetSize(e.member, false, tl))?;
                                        sift_pg_base::guard::copy_opt(
                                            u64_p::<u8>(e.member).cast_const(),
                                            by.add(off),
                                            sz,
                                        );
                                        dst_e.member = off as u64;
                                        off += maxalign(sz);
                                    }
                                }
                            }
                            c_try(|| shm_toc_insert(toc.cast(), 6, sh.cast()))?;
                        }
                        c_try(|| {
                            SerializeSnapshot((*pn).snap, sn);
                            shm_toc_insert(toc.cast(), 4, sn.cast());
                            shm_toc_insert(toc.cast(), 1, ch);
                            shm_toc_insert(toc.cast(), 5, us);
                            sift_agg_par_node_initialize(pn, pcxt, ch.cast());
                            LaunchParallelWorkers(pcxt);
                        })?;
                        fast_workers(opaque(pcxt), opaque(pinfo.as_mut_ptr()));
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
                                    sift_pwt_accum(us.cast(), (i - 1) as usize);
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
            drop(_old_mcxt);
            c_try(|| MemoryContextDelete(cx.cast()))?;
            run_res?;
            Ok(launched)
        })
    }
}
