use crate::c::sift_host_free;
use crate::f2::storage::abi::base::CColValue;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2::storage::build::du::{
    DeleteMetadata, UniqueIndex, WriteDeletes, res_to_status, reset_mcxt, unit_to_status,
};
use crate::f2::storage::l0::uniq::pg::{
    BTEQUAL_STRATEGY, INDEX_MAX_KEYS, NUMERICOID, PublishedProbe, Row, SIFT_BUDGET_MAINT_MEM,
    SIFT_CELL_INT, SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SK_ISNULL, SNAPSHOT_DIRTY,
    UniqueBuild, UniqueInsert, UniqueKey, WarmProbeArgs, eq_keys, index_meta, item_ptr_eq, judge,
    key_equal, key_has_null, key_hash, key_init, probe_staged, published_plan, registry_key,
    row_has_key, warm_probe,
};
use crate::f2::storage::l0::uniq::unique::sift_f2_unique_key_exact;
use crate::f2::storage::l0::uniq::{
    CItemPointerData, CUniqConflict, CUniqHits, CUniqKey, CUniqLookup, SIZEOF_PART_TAIL_VIEW,
    SIZEOF_PARTITION_ENTRY, plan_npartitions, plan_partitions, plan_partlists, plan_tails,
    tv_l0_head,
};
use crate::f2::storage::root::cache::sift_f2_manifest_meta;
use crate::guard::call_host;
use crate::host::sift_mem_budget_bytes;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub unsafe fn sift_r3_uniq_insert_state_try(
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<*mut c_void, SiftError> {
            let mut ir = sift_pg_base::req!(DeleteMetadata; kind: 2, relation: info.cast());
            {
                ir.inspect(8)
            };
            let mut u = ir.state;
            if u.is_null() {
                let ii_cx = ir.context;
                let has_exprs = ir.mode != 0;
                let old = { sift_r3_mcxt_current() };
                {
                    sift_r3_mcxt_switch(ii_cx.cast())
                };
                let init_res = (|| -> Result<*mut c_void, SiftError> {
                    let mut ar = sift_pg_base::req!(UniqueIndex; mode: 5, index: ii_cx.cast(), value: size_of::<UniqueInsert>() as u64);
                    {
                        ar.executor_result()?
                    };
                    let ui = ar.heap.cast::<UniqueInsert>();
                    let mut pcx =
                        sift_pg_base::req!(WriteDeletes; kind: 13, relation: ii_cx.cast());
                    pcx.page = c"sift unique probe".as_ptr().cast_mut().cast();
                    {
                        pcx.delete_result()?
                    };
                    {
                        (*ui).probe_cx = pcx.snapshot.cast()
                    };
                    {
                        key_init(&mut (*ui).k, index)?
                    };
                    let estate = if has_exprs {
                        let mut er = UniqueIndex::default();
                        {
                            er.executor_result()?
                        };
                        er.heap
                    } else {
                        ptr::null_mut()
                    };
                    {
                        (*ui).row = Row {
                            index,
                            info,
                            estate: estate.cast(),
                        };
                    }
                    Ok(ui.cast())
                })();
                {
                    sift_r3_mcxt_switch(old)
                };
                u = init_res?;
                let mut sr = sift_pg_base::req!(DeleteMetadata; kind: 3, relation: info.cast(), state: u.cast());
                {
                    sr.inspect(8)
                };
            }
            Ok(u)
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(u) = v {
            *out = u;
        }
        st
    }
}
#[derive(Debug)]
pub struct SiftR3UniqInsertPrepTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub u_ptr: *mut c_void,
    pub index: *mut HostRel,
    pub values: *const usize,
    pub isnull: *const bool,
    pub skip_null_out: &'a0 mut bool,
    pub hash_out: &'a1 mut u32,
    pub rk_out: &'a2 mut CUniqKey,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_r3_uniq_insert_prep_try(
    SiftR3UniqInsertPrepTryArgs {
        u_ptr,
        index,
        values,
        isnull,
        skip_null_out,
        hash_out,
        rk_out,
        err,
    }: SiftR3UniqInsertPrepTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let u = { &*u_ptr.cast::<UniqueInsert>() };
            let skip = { key_has_null(&u.k, isnull) } && !u.k.nulls_not_distinct;
            *skip_null_out = skip;
            if !skip {
                let h = { key_hash(&u.k, values, isnull)? };
                *hash_out = h;
                {
                    registry_key(&u.k, index, h, values, isnull, rk_out)?
                };
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_uniq_stage_row_try(
    index: *mut HostRel,
    values: *const usize,
    isnull: *const bool,
    heap_tid: *const CItemPointerData,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(UniqueIndex; kind: 4, index: index.cast(), heap: values.cast_mut().cast(), key: isnull.cast_mut().cast(), slot: heap_tid.cast_mut().cast());
    unsafe { r.executor(err) }
}
#[derive(Debug)]
pub struct SiftR3UniqWarmProbeTryArgs<'a0, 'a1> {
    pub u_ptr: *mut c_void,
    pub heap: *mut HostRel,
    pub rk: &'a0 CUniqKey,
    pub values: *const usize,
    pub isnull: *const bool,
    pub allow_cover: bool,
    pub warm_buf: *mut c_void,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_uniq_warm_probe_try(
    SiftR3UniqWarmProbeTryArgs {
        u_ptr,
        heap,
        rk,
        values,
        isnull,
        allow_cover,
        warm_buf,
        err,
    }: SiftR3UniqWarmProbeTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let u = { &mut *u_ptr.cast::<UniqueInsert>() };
        let (v, st) = {
            res_to_status(
                warm_probe(WarmProbeArgs {
                    k: &mut u.k,
                    row: &u.row,
                    heap,
                    rk,
                    values,
                    isnull,
                    allow_cover,
                    cx: u.probe_cx,
                }),
                err,
            )
        };
        if let Some(p) = v {
            {
                *warm_buf.cast::<PublishedProbe>() = p
            };
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_reset_probe_cx(u_ptr: *mut c_void) {
    unsafe {
        let u = &*u_ptr.cast::<UniqueInsert>();
        reset_mcxt(u.probe_cx);
    }
}
pub unsafe fn sift_r3_uniq_wait_conflict_try(
    heap: *mut HostRel,
    c: &CUniqConflict,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let cr = &*c;
    let mut r = sift_pg_base::req!(UniqueIndex; kind: 5, index: heap.cast(), heap: ((&raw const cr.at).cast_mut()).cast(), oid: cr.xwait, block: cr.token);
    unsafe { r.executor(err) }
}
#[derive(Debug)]
pub struct SiftR3UniqFindConflictTryArgs<'a0, 'a1, 'a2> {
    pub u_ptr: *mut c_void,
    pub heap: *mut HostRel,
    pub rk: &'a0 CUniqKey,
    pub values: *const usize,
    pub isnull: *const bool,
    pub self_tid: *const CItemPointerData,
    pub warm_buf: *mut c_void,
    pub c_out: &'a1 mut CUniqConflict,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_r3_uniq_find_conflict_try(
    SiftR3UniqFindConflictTryArgs {
        u_ptr,
        heap,
        rk,
        values,
        isnull,
        self_tid,
        warm_buf,
        c_out,
        err,
    }: SiftR3UniqFindConflictTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *c_out = CUniqConflict::default();
        let res = (|| -> Result<(), SiftError> {
            let u = { &mut *u_ptr.cast::<UniqueInsert>() };
            let warm = { &mut *warm_buf.cast::<PublishedProbe>() };
            let c = &mut *c_out;
            let self_t = { *self_tid };
            let mut hits = CUniqHits {
                n: 0,
                _pad: 0,
                hit: ptr::null_mut(),
            };
            {
                probe_staged(u.row.index, rk, &mut hits)?
            };
            let staged_res = (|| -> Result<(), SiftError> {
                let mut dirty = [0u64; 32];
                let mut dr =
                    sift_pg_base::req!(DeleteMetadata; relation: (dirty.as_mut_ptr()).cast());
                {
                    dr.inspect(8)
                };
                let mut br = sift_pg_base::req!(UniqueIndex; index: heap.cast());
                {
                    br.publish_result()?
                };
                let fetch = br.heap;
                let slot = br.key;
                let loop_res = (|| -> Result<(), SiftError> {
                    for i in 0..hits.n as usize {
                        if c.found != 0 {
                            break;
                        }
                        let hit = { *hits.hit.add(i) };
                        let mut at = hit.tid;
                        let mut fr = sift_pg_base::req!(UniqueIndex; kind: 1, index: fetch.cast(), heap: (&raw mut at).cast(), key: (dirty.as_mut_ptr()).cast(), slot: slot.cast());
                        while c.found == 0 {
                            {
                                fr.publish_result()?
                            };
                            if fr.mode == 0 {
                                break;
                            }
                            if !item_ptr_eq(self_t, at)
                                && (!hit.external || {
                                    row_has_key(&u.k, &u.row, slot.cast(), values, isnull)?
                                })
                            {
                                {
                                    judge(c, dirty.as_mut_ptr().cast(), at, true)
                                };
                            }
                            if fr.result_code == 0 {
                                break;
                            }
                        }
                    }
                    Ok(())
                })();
                let mut er = sift_pg_base::req!(UniqueIndex; kind: 2, index: fetch.cast(), heap: slot.cast());
                let _ = { er.publish_result() };
                loop_res
            })();
            if !hits.hit.is_null() {
                {
                    sift_host_free(hits.hit)
                };
            }
            staged_res?;
            if c.found == 0 {
                let meta = { sift_f2_manifest_meta(u.row.index) };
                if meta.manifest_version != warm.version || meta.scope_dir_gen != warm.scope_gen {
                    *warm = {
                        warm_probe(WarmProbeArgs {
                            k: &mut u.k,
                            row: &u.row,
                            heap,
                            rk,
                            values,
                            isnull,
                            allow_cover: false,
                            cx: u.probe_cx,
                        })?
                    };
                }
                let plan = { published_plan(&mut u.k, &u.row, heap, rk, warm, u.probe_cx)? };
                let np = plan_npartitions(plan);
                let tails = plan_tails(plan);
                let parts = plan_partitions(plan);
                let plists = plan_partlists(plan);
                let mut empty = true;
                for i in 0..np as usize {
                    let l0 = if !tails.is_null() {
                        tv_l0_head({ tails.add(i * SIZEOF_PART_TAIL_VIEW) })
                    } else {
                        *parts.add(i * SIZEOF_PARTITION_ENTRY + 104).cast::<u32>()
                    };
                    if l0 != INVALID_BLOCK_NUMBER || { (*plists.add(i)).nparts > 0 } {
                        empty = false;
                        break;
                    }
                }
                if !empty {
                    let mut dirty = [0u64; 32];
                    let mut dr =
                        sift_pg_base::req!(DeleteMetadata; relation: (dirty.as_mut_ptr()).cast());
                    {
                        dr.inspect(8)
                    };
                    let mut keys_buf = [0u64; INDEX_MAX_KEYS * 10];
                    {
                        eq_keys(&u.k, values, isnull, keys_buf.as_mut_ptr().cast())?
                    };
                    let mut br = sift_pg_base::req!(UniqueIndex; index: heap.cast());
                    {
                        br.publish_result()?
                    };
                    let fetch_unused = br.heap;
                    let slot = br.key;
                    let mut sr = sift_pg_base::req!(UniqueIndex; kind: 5, mode: u.k.n, index: heap.cast(), heap: u.row.index.cast(), key: (dirty.as_mut_ptr()).cast(), slot: (keys_buf.as_mut_ptr()).cast(), context: plan.cast_mut().cast());
                    let scan_res = { sr.publish_result() };
                    if let Err(e) = scan_res {
                        let mut er = sift_pg_base::req!(UniqueIndex; kind: 2, index: fetch_unused.cast(), heap: slot.cast());
                        let _ = { er.publish_result() };
                        return Err(e);
                    }
                    let scan = sr.values;
                    let scan_loop = (|| -> Result<(), SiftError> {
                        while c.found == 0 {
                            let mut nr = sift_pg_base::req!(UniqueIndex; kind: 6, index: scan.cast(), heap: slot.cast());
                            {
                                nr.publish_result()?
                            };
                            if nr.mode == 0 {
                                break;
                            }
                            let mut tid = CItemPointerData::default();
                            let mut tr = sift_pg_base::req!(DeleteMetadata; relation: slot.cast());
                            tr.descriptor = (&raw mut tid).cast();
                            {
                                tr.inspect(7)
                            };
                            if !item_ptr_eq(self_t, tid) && {
                                row_has_key(&u.k, &u.row, slot.cast(), values, isnull)?
                            } {
                                {
                                    judge(c, dirty.as_mut_ptr().cast(), tid, false)
                                };
                            }
                        }
                        Ok(())
                    })();
                    let mut endr = sift_pg_base::req!(UniqueIndex; kind: 7, index: scan.cast());
                    let _ = { endr.publish_result() };
                    {
                        crate::storage::l0::uniq::pg::du_drop_fetch_slot(
                            fetch_unused.cast(),
                            slot.cast(),
                        )
                    };
                    scan_loop?;
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_uniq_key_violation_try(
    index: *mut HostRel,
    heap: *mut HostRel,
    values: *const usize,
    isnull: *const bool,
    building: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(UniqueIndex; kind: 4, mode: i32::from(building), index: index.cast(), heap: heap.cast(), key: values.cast_mut().cast(), slot: isnull.cast_mut().cast());
    unsafe { r.conflict(err) }
}
pub unsafe fn sift_r3_uniq_lookup_try(
    scan: *mut sift_abi::HostIndexScan,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut CUniqLookup,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *ok_out = false
        };
        let res = (|| -> Result<bool, SiftError> {
            let mut sr = sift_pg_base::req!(DeleteMetadata; kind: -1, relation: scan.cast());
            {
                sr.inspect(6)
            };
            let index = sr.state;
            let heap = sr.context;
            let snap = sr.descriptor;
            let snap_type = sr.mode;
            let want_itup = sr.result_code != 0;
            let nkeys = sr.count;
            let im = { index_meta(index.cast(), -1) };
            if snap.is_null()
                || snap_type != SNAPSHOT_DIRTY
                || heap.is_null()
                || want_itup
                || im.count == 0
                || nkeys != im.mode
            {
                return Ok(false);
            }
            let mut values = [0usize; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            for i in 0..nkeys as usize {
                let mut kr =
                    sift_pg_base::req!(DeleteMetadata; kind: i as i32, relation: scan.cast());
                {
                    kr.inspect(6)
                };
                if kr.mode != (i as i32) + 1 || kr.result_code != BTEQUAL_STRATEGY {
                    return Ok(false);
                }
                isnull[i] = (kr.count & SK_ISNULL) != 0;
                values[i] = if isnull[i] { 0 } else { kr.value as usize };
            }
            let mut k = { core::mem::zeroed::<UniqueKey>() };
            {
                key_init(&mut k, index.cast())?
            };
            if { key_has_null(&k, isnull.as_ptr()) } && !k.nulls_not_distinct {
                return Ok(false);
            }
            let mut rk = CUniqKey::default();
            let h = { key_hash(&k, values.as_ptr(), isnull.as_ptr())? };
            {
                registry_key(
                    &k,
                    index.cast(),
                    h,
                    values.as_ptr(),
                    isnull.as_ptr(),
                    &mut rk,
                )?
            };
            {
                probe_staged(index.cast(), &rk, &mut (*out).hits)?
            };
            let mut bir = sift_pg_base::req!(UniqueIndex; mode: 2, index: index.cast());
            {
                bir.executor_result()?
            };
            let info = bir.heap;
            let mut iir = sift_pg_base::req!(DeleteMetadata; kind: 2, relation: info.cast());
            {
                iir.inspect(8)
            };
            let estate = if iir.mode != 0 {
                let mut er = UniqueIndex::default();
                {
                    er.executor_result()?
                };
                er.heap
            } else {
                ptr::null_mut()
            };
            let row = Row {
                index: index.cast(),
                info: info.cast(),
                estate: estate.cast(),
            };
            let p_res = (|| -> Result<*const c_void, SiftError> {
                let warm = {
                    warm_probe(WarmProbeArgs {
                        k: &mut k,
                        row: &row,
                        heap: heap.cast(),
                        rk: &rk,
                        values: values.as_ptr(),
                        isnull: isnull.as_ptr(),
                        allow_cover: true,
                        cx,
                    })?
                };
                published_plan(&mut k, &row, heap.cast(), &rk, &warm, cx)
            })();
            if !estate.is_null() {
                let mut fr = sift_pg_base::req!(UniqueIndex; kind: 1, index: estate.cast());
                let _ = { fr.executor_result() };
            }
            {
                (*out).plan = p_res?
            };
            Ok(true)
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(ok) = v {
            {
                *ok_out = ok
            };
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_order_violation_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    f_ptr: *const c_void,
    key: *const u8,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let mut sr = sift_pg_base::req!(UniqueIndex; kind: 4, index: index.cast());
            {
                sr.probe_result()?
            };
            let schema = { &*sr.heap.cast::<CSiftColSchema>() };
            let f = { &*f_ptr.cast::<CSiftF2Rel>() };
            let mut values = [0usize; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            let mut p = key;
            let n = { index_meta(index, -1).mode } as usize;
            for k in 0..n {
                let mi = { index_meta(index, k as i32) };
                let col = usize::from(f.key_cols[k]);
                let len = u32::from_ne_bytes({ *(p.cast::<[u8; 4]>()) });
                p = p.add(4);
                isnull[k] = len == u32::MAX;
                if isnull[k] {
                    continue;
                }
                let mut cell = { core::mem::zeroed::<CColValue>() };
                if { *f.kinds.add(col) } == SIFT_CELL_INT as i32 {
                    cell.v_bits = u64::from_ne_bytes({ *(p.cast::<[u8; 8]>()) });
                } else {
                    cell.v_bits = p as usize as u64;
                    cell.len = len;
                }
                let mut vr = UniqueIndex {
                    kind: 2,
                    mode: mi.detail,
                    result_code: mi.ordinal,
                    oid: mi.oid,
                    index: ({ schema.cols.add(col) }).cast(),
                    heap: ((&raw const cell).cast_mut()).cast(),
                    ..Default::default()
                };
                {
                    vr.probe_result()?
                };
                values[k] = vr.value as usize;
                p = p.add(len as usize);
            }
            call_host(|eb| {
                sift_r3_uniq_key_violation_try(
                    index,
                    heap,
                    values.as_ptr(),
                    isnull.as_ptr(),
                    true,
                    eb,
                )
            })
        })()
    }
}
pub unsafe fn sift_r3_uniq_build_begin_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    npart: c_int,
    sort: *mut c_void,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *out = ptr::null_mut()
        };
        let res = (|| -> Result<*mut c_void, SiftError> {
            let im = { index_meta(index, -1) };
            if im.count == 0 {
                return Ok(ptr::null_mut());
            }
            let n = im.mode;
            for i in 0..n as usize {
                let mi = { index_meta(index, i as i32) };
                if !{ sift_f2_unique_key_exact(mi.oid, mi.block) } {
                    let mut er = sift_pg_base::req!(UniqueIndex; kind: 5, index: mi.state.cast(), oid: mi.oid);
                    {
                        er.conflict_result()?
                    };
                }
            }
            let mut ar = UniqueIndex {
                mode: 5,
                index: ({ sift_r3_mcxt_current() }).cast(),
                value: size_of::<UniqueBuild>() as u64,
                ..Default::default()
            };
            {
                ar.executor_result()?
            };
            let u = ar.heap.cast::<UniqueBuild>();
            {
                (*u).heap = heap;
                (*u).index = index;
                key_init(&mut (*u).key, index)?;
            }
            let kb = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, npart, 2) / 1024) as i32;
            let mut tr = UniqueIndex {
                mode: { (*u).key.n },
                result_code: kb,
                index: index.cast(),
                heap: ({ (*u).key.lt.as_mut_ptr() }).cast(),
                key: ({ (*u).key.collation.as_mut_ptr() }).cast(),
                ..Default::default()
            };
            tr.values = sort;
            {
                tr.sort_result()?
            };
            {
                (*u).desc = tr.slot.cast();
                (*u).sort = tr.context.cast();
                (*u).put = tr.nulls.cast();
            }
            Ok(u.cast())
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(u) = v {
            {
                *out = u
            };
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_build_add_try(
    u_ptr: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let u = { &*u_ptr.cast::<UniqueBuild>() };
        if { key_has_null(&u.key, isnull) } && !u.key.nulls_not_distinct {
            return SiftStatus::Ok;
        }
        let mut r = sift_pg_base::req!(UniqueIndex; kind: 1, mode: u.key.n, index: u.sort.cast(), heap: u.put.cast(), key: values.cast_mut().cast(), slot: isnull.cast_mut().cast());
        r.sort(err)
    }
}
pub unsafe fn sift_r3_uniq_build_end_try(
    u_ptr: *mut c_void,
    partial: bool,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let u = { &*u_ptr.cast::<UniqueBuild>() };
            let mut pr = sift_pg_base::req!(UniqueIndex; kind: 2, index: u.sort.cast());
            {
                pr.sort_result()?
            };
            if !partial {
                let make_slot = |desc: *mut c_void| -> Result<*mut c_void, SiftError> {
                    let mut sr = sift_pg_base::req!(UniqueIndex; kind: 3, index: desc.cast());
                    {
                        sr.sort_result()?
                    };
                    Ok(sr.heap.cast())
                };
                let mut prev = make_slot(u.desc.cast())?;
                let mut cur = make_slot(u.desc.cast())?;
                let loop_res = (|| -> Result<(), SiftError> {
                    loop {
                        let mut gr = sift_pg_base::req!(UniqueIndex; kind: 4, index: u.sort.cast(), heap: cur.cast());
                        {
                            gr.sort_result()?
                        };
                        if gr.mode == 0 {
                            break;
                        }
                        let mut pi = sift_pg_base::req!(DeleteMetadata; relation: prev.cast());
                        {
                            pi.inspect(7)
                        };
                        let mut ci = sift_pg_base::req!(DeleteMetadata; relation: cur.cast());
                        {
                            ci.inspect(7)
                        };
                        if pi.kind == 0 && {
                            key_equal(
                                &u.key,
                                pi.state.cast(),
                                pi.context.cast(),
                                ci.state.cast(),
                                ci.context.cast(),
                            )?
                        } {
                            call_host(|eb| {
                                sift_r3_uniq_key_violation_try(
                                    u.index,
                                    u.heap,
                                    ci.state.cast(),
                                    ci.context.cast(),
                                    true,
                                    eb,
                                )
                            })?;
                        }
                        core::mem::swap(&mut prev, &mut cur);
                    }
                    Ok(())
                })();
                {
                    crate::storage::l0::uniq::pg::du_drop_fetch_slot(ptr::null_mut(), prev.cast());
                    crate::storage::l0::uniq::pg::du_drop_fetch_slot(ptr::null_mut(), cur.cast());
                }
                loop_res?;
            }
            let mut er =
                sift_pg_base::req!(UniqueIndex; kind: 5, index: u.sort.cast(), heap: u.put.cast());
            er.sort_result()
        })()
    }
}
pub unsafe fn sift_r3_uniq_order_matches_try(
    index: *mut HostRel,
    f_ptr: *const c_void,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<bool, SiftError> {
            let im = { index_meta(index, -1) };
            let n = im.mode;
            let f = { &*f_ptr.cast::<CSiftF2Rel>() };
            if im.count == 0 || f.nkey < n {
                return Ok(false);
            }
            let mut sr = sift_pg_base::req!(UniqueIndex; kind: 4, index: index.cast());
            {
                sr.probe_result()?
            };
            let schema = { &*sr.heap.cast::<CSiftColSchema>() };
            for k in 0..n as usize {
                let d = { &*schema.cols.add(usize::from(f.key_cols[k])) };
                let mi = { index_meta(index, k as i32) };
                let mut br = sift_pg_base::req!(UniqueIndex; kind: 3, oid: mi.oid);
                {
                    br.conflict_result()?
                };
                let path_first = if d.path.is_null() {
                    0
                } else {
                    *(d.path as *const u8)
                };
                if d.attno != (k as i16) + 1
                    || path_first != 0
                    || d.lane != 0
                    || d.kind != SIFT_COLK_SCALAR
                    || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) != 0
                    || br.block == NUMERICOID
                    || !{ sift_f2_unique_key_exact(mi.oid, mi.block) }
                {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(ok) = v {
            {
                *out = ok
            };
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_check_live_self_try(
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    tid: *const CItemPointerData,
    skip_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *skip_out = false;
        let mut iir = sift_pg_base::req!(DeleteMetadata; kind: 2, relation: info.cast());
        {
            iir.inspect(8)
        };
        if iir.result_code == 0 {
            return SiftStatus::Ok;
        }
        let mut cand = { *tid };
        let mut cr = sift_pg_base::req!(UniqueIndex; kind: 3, index: heap.cast(), heap: (&raw mut cand).cast());
        let st = { cr.publish(err) };
        if st == SiftStatus::Ok && cr.mode == 0 {
            *skip_out = true;
        }
        st
    }
}
pub fn sift_r3_uniq_index_nkeyatts(index: *mut HostRel) -> c_int {
    unsafe { index_meta(index, -1).mode }
}
pub fn sift_r3_uniq_index_nulls_not_distinct(index: *mut HostRel) -> bool {
    unsafe { index_meta(index, -1).result_code != 0 }
}
