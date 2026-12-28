use crate::c::sift_host_free;
use crate::f2::storage::abi::base::CColValue;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2::storage::build::du::{
    SiftF2DuReq, du_fast, du_op, du_op_res, res_to_status, reset_mcxt, unit_to_status,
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
use crate::host::sift_mem_budget_bytes;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_r3_uniq_insert_state_try(
    index: *mut HostRel,
    info: *mut c_void,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<*mut c_void, SiftError> {
            let mut ir = SiftF2DuReq::default().with_i32s([2]).p(0, info);
            du_fast(8, &mut ir);
            let mut u = ir.p[1];
            if u.is_null() {
                let ii_cx = ir.p[2];
                let has_exprs = ir.i32s[1] != 0;
                let old = sift_r3_mcxt_current();
                sift_r3_mcxt_switch(ii_cx.cast());
                let init_res = (|| -> Result<*mut c_void, SiftError> {
                    let mut ar = SiftF2DuReq::default()
                        .with_i32s([0, 5])
                        .p(0, ii_cx)
                        .with_u64s([size_of::<UniqueInsert>() as u64]);
                    du_op_res(12, &mut ar)?;
                    let ui = ar.p[1].cast::<UniqueInsert>();
                    let mut pcx = SiftF2DuReq::default().with_i32s([13]).p(0, ii_cx);
                    pcx.p[2] = c"sift unique probe".as_ptr().cast_mut().cast();
                    du_op_res(1, &mut pcx)?;
                    (*ui).probe_cx = pcx.p[1].cast();
                    key_init(&mut (*ui).k, index)?;
                    let estate = if has_exprs {
                        let mut er = SiftF2DuReq::default().with_i32s([0, 0]);
                        du_op_res(12, &mut er)?;
                        er.p[1]
                    } else {
                        ptr::null_mut()
                    };
                    (*ui).row = Row {
                        index,
                        info,
                        estate: estate.cast(),
                    };
                    Ok(ui.cast())
                })();
                sift_r3_mcxt_switch(old);
                u = init_res?;
                let mut sr = SiftF2DuReq::default().with_i32s([3]).ptrs((info, u));
                du_fast(8, &mut sr);
            }
            Ok(u)
        })();
        let (v, st) = res_to_status(res, err);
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
            let u = &*u_ptr.cast::<UniqueInsert>();
            let skip = key_has_null(&u.k, isnull) && !u.k.nulls_not_distinct;
            *skip_null_out = skip;
            if !skip {
                let h = key_hash(&u.k, values, isnull)?;
                *hash_out = h;
                registry_key(&u.k, index, h, values, isnull, rk_out)?;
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
    let mut r = SiftF2DuReq::default().with_i32s([4]).ptrs((
        index,
        values.cast_mut(),
        isnull.cast_mut(),
        heap_tid.cast_mut(),
    ));
    unsafe { du_op(12, &mut r, err) }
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
        let u = &mut *u_ptr.cast::<UniqueInsert>();
        let (v, st) = res_to_status(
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
        );
        if let Some(p) = v {
            *warm_buf.cast::<PublishedProbe>() = p;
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
    let mut r = SiftF2DuReq::default()
        .with_i32s([5])
        .ptrs((heap, (&raw const cr.at).cast_mut()))
        .with_u32s([cr.xwait, cr.token]);
    unsafe { du_op(12, &mut r, err) }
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
    *c_out = CUniqConflict::default();
    let res = (|| -> Result<(), SiftError> {
        let u = unsafe { &mut *u_ptr.cast::<UniqueInsert>() };
        let warm = unsafe { &mut *warm_buf.cast::<PublishedProbe>() };
        let c = &mut *c_out;
        let self_t = unsafe { *self_tid };
        let mut hits = CUniqHits {
            n: 0,
            _pad: 0,
            hit: ptr::null_mut(),
        };
        unsafe { probe_staged(u.row.index, rk, &mut hits)? };
        let staged_res = (|| -> Result<(), SiftError> {
            let mut dirty = [0u64; 32];
            let mut dr = SiftF2DuReq::default()
                .with_i32s([0])
                .p(0, dirty.as_mut_ptr());
            du_fast(8, &mut dr);
            let mut br = SiftF2DuReq::default().with_i32s([0]).p(0, heap);
            du_op_res(13, &mut br)?;
            let fetch = br.p[1];
            let slot = br.p[2];
            let loop_res = (|| -> Result<(), SiftError> {
                for i in 0..hits.n as usize {
                    if c.found != 0 {
                        break;
                    }
                    let hit = unsafe { *hits.hit.add(i) };
                    let mut at = hit.tid;
                    let mut fr = SiftF2DuReq::default().with_i32s([1]).ptrs((
                        fetch,
                        &raw mut at,
                        dirty.as_mut_ptr(),
                        slot,
                    ));
                    while c.found == 0 {
                        du_op_res(13, &mut fr)?;
                        if fr.i32s[1] == 0 {
                            break;
                        }
                        if !item_ptr_eq(self_t, at)
                            && (!hit.external
                                || unsafe { row_has_key(&u.k, &u.row, slot, values, isnull)? })
                        {
                            judge(c, dirty.as_mut_ptr().cast(), at, true);
                        }
                        if fr.i32s[2] == 0 {
                            break;
                        }
                    }
                }
                Ok(())
            })();
            let mut er = SiftF2DuReq::default().with_i32s([2]).ptrs((fetch, slot));
            let _ = du_op_res(13, &mut er);
            loop_res
        })();
        if !hits.hit.is_null() {
            unsafe { sift_host_free(hits.hit) };
        }
        staged_res?;
        if c.found == 0 {
            let meta = unsafe { sift_f2_manifest_meta(u.row.index) };
            if meta.manifest_version != warm.version || meta.scope_dir_gen != warm.scope_gen {
                *warm = unsafe {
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
            let plan = unsafe { published_plan(&mut u.k, &u.row, heap, rk, warm, u.probe_cx)? };
            let np = plan_npartitions(plan);
            let tails = plan_tails(plan);
            let parts = plan_partitions(plan);
            let plists = plan_partlists(plan);
            let mut empty = true;
            for i in 0..np as usize {
                let l0 = if !tails.is_null() {
                    tv_l0_head(unsafe { tails.add(i * SIZEOF_PART_TAIL_VIEW) })
                } else {
                    unsafe { *parts.add(i * SIZEOF_PARTITION_ENTRY + 104).cast::<u32>() }
                };
                if l0 != INVALID_BLOCK_NUMBER || unsafe { (*plists.add(i)).nparts > 0 } {
                    empty = false;
                    break;
                }
            }
            if !empty {
                let mut dirty = [0u64; 32];
                let mut dr = SiftF2DuReq::default()
                    .with_i32s([0])
                    .p(0, dirty.as_mut_ptr());
                du_fast(8, &mut dr);
                let mut keys_buf = [0u64; INDEX_MAX_KEYS * 10];
                unsafe { eq_keys(&u.k, values, isnull, keys_buf.as_mut_ptr().cast())? };
                let mut br = SiftF2DuReq::default().with_i32s([0]).p(0, heap);
                du_op_res(13, &mut br)?;
                let fetch_unused = br.p[1];
                let slot = br.p[2];
                let mut sr = SiftF2DuReq::default().with_i32s([5, u.k.n]).ptrs((
                    heap,
                    u.row.index,
                    dirty.as_mut_ptr(),
                    keys_buf.as_mut_ptr(),
                    plan.cast_mut(),
                ));
                let scan_res = du_op_res(13, &mut sr);
                if let Err(e) = scan_res {
                    let mut er = SiftF2DuReq::default()
                        .with_i32s([2])
                        .ptrs((fetch_unused, slot));
                    let _ = du_op_res(13, &mut er);
                    return Err(e);
                }
                let scan = sr.p[5];
                let scan_loop = (|| -> Result<(), SiftError> {
                    while c.found == 0 {
                        let mut nr = SiftF2DuReq::default().with_i32s([6]).ptrs((scan, slot));
                        du_op_res(13, &mut nr)?;
                        if nr.i32s[1] == 0 {
                            break;
                        }
                        let mut tid = CItemPointerData::default();
                        let mut tr = SiftF2DuReq::default().p(0, slot);
                        tr.p[3] = (&raw mut tid).cast();
                        du_fast(7, &mut tr);
                        if !item_ptr_eq(self_t, tid)
                            && unsafe { row_has_key(&u.k, &u.row, slot, values, isnull)? }
                        {
                            judge(c, dirty.as_mut_ptr().cast(), tid, false);
                        }
                    }
                    Ok(())
                })();
                let mut endr = SiftF2DuReq::default().with_i32s([7]).p(0, scan);
                let _ = du_op_res(13, &mut endr);
                unsafe {
                    crate::storage::l0::uniq::pg::du_drop_fetch_slot(fetch_unused, slot.cast())
                };
                scan_loop?;
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}
pub unsafe fn sift_r3_uniq_key_violation_try(
    index: *mut HostRel,
    heap: *mut HostRel,
    values: *const usize,
    isnull: *const bool,
    building: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default()
        .with_i32s([4, i32::from(building)])
        .ptrs((index, heap, values.cast_mut(), isnull.cast_mut()));
    unsafe { du_op(11, &mut r, err) }
}
pub unsafe fn sift_r3_uniq_lookup_try(
    scan: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut CUniqLookup,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        let res = (|| -> Result<bool, SiftError> {
            let mut sr = SiftF2DuReq::default().with_i32s([-1]).p(0, scan);
            du_fast(6, &mut sr);
            let index = sr.p[1];
            let heap = sr.p[2];
            let snap = sr.p[3];
            let snap_type = sr.i32s[1];
            let want_itup = sr.i32s[2] != 0;
            let nkeys = sr.i32s[3];
            let im = index_meta(index.cast(), -1);
            if snap.is_null()
                || snap_type != SNAPSHOT_DIRTY
                || heap.is_null()
                || want_itup
                || im.i32s[3] == 0
                || nkeys != im.i32s[1]
            {
                return Ok(false);
            }
            let mut values = [0usize; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            for i in 0..nkeys as usize {
                let mut kr = SiftF2DuReq::default().with_i32s([i as i32]).p(0, scan);
                du_fast(6, &mut kr);
                if kr.i32s[1] != (i as i32) + 1 || kr.i32s[2] != BTEQUAL_STRATEGY {
                    return Ok(false);
                }
                isnull[i] = (kr.i32s[3] & SK_ISNULL) != 0;
                values[i] = if isnull[i] { 0 } else { kr.u64s[0] as usize };
            }
            let mut k = <UniqueKey as FromZeros>::new_zeroed();
            key_init(&mut k, index.cast())?;
            if key_has_null(&k, isnull.as_ptr()) && !k.nulls_not_distinct {
                return Ok(false);
            }
            let mut rk = CUniqKey::default();
            let h = key_hash(&k, values.as_ptr(), isnull.as_ptr())?;
            registry_key(
                &k,
                index.cast(),
                h,
                values.as_ptr(),
                isnull.as_ptr(),
                &mut rk,
            )?;
            probe_staged(index.cast(), &rk, &mut (*out).hits)?;
            let mut bir = SiftF2DuReq::default().with_i32s([0, 2]).p(0, index);
            du_op_res(12, &mut bir)?;
            let info = bir.p[1];
            let mut iir = SiftF2DuReq::default().with_i32s([2]).p(0, info);
            du_fast(8, &mut iir);
            let estate = if iir.i32s[1] != 0 {
                let mut er = SiftF2DuReq::default().with_i32s([0, 0]);
                du_op_res(12, &mut er)?;
                er.p[1]
            } else {
                ptr::null_mut()
            };
            let row = Row {
                index: index.cast(),
                info,
                estate: estate.cast(),
            };
            let p_res = (|| -> Result<*const c_void, SiftError> {
                let warm = warm_probe(WarmProbeArgs {
                    k: &mut k,
                    row: &row,
                    heap: heap.cast(),
                    rk: &rk,
                    values: values.as_ptr(),
                    isnull: isnull.as_ptr(),
                    allow_cover: true,
                    cx,
                })?;
                published_plan(&mut k, &row, heap.cast(), &rk, &warm, cx)
            })();
            if !estate.is_null() {
                let mut fr = SiftF2DuReq::default().with_i32s([1]).p(0, estate);
                let _ = du_op_res(12, &mut fr);
            }
            (*out).plan = p_res?;
            Ok(true)
        })();
        let (v, st) = res_to_status(res, err);
        if let Some(ok) = v {
            *ok_out = ok;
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
            let mut sr = SiftF2DuReq::default().with_i32s([4]).p(0, index);
            du_op_res(10, &mut sr)?;
            let schema = &*sr.p[1].cast::<CSiftColSchema>();
            let f = &*f_ptr.cast::<CSiftF2Rel>();
            let mut values = [0usize; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            let mut p = key;
            let n = index_meta(index, -1).i32s[1] as usize;
            for k in 0..n {
                let mi = index_meta(index, k as i32);
                let col = usize::from(f.key_cols[k]);
                let len = u32::from_ne_bytes(*(p.cast::<[u8; 4]>()));
                p = p.add(4);
                isnull[k] = len == u32::MAX;
                if isnull[k] {
                    continue;
                }
                let mut cell = <CColValue as FromZeros>::new_zeroed();
                if *f.kinds.add(col) == SIFT_CELL_INT as i32 {
                    cell.v_bits = u64::from_ne_bytes(*(p.cast::<[u8; 8]>()));
                } else {
                    cell.v_bits = p as usize as u64;
                    cell.len = len;
                }
                let mut vr = SiftF2DuReq::default()
                    .with_i32s([2, mi.i32s[4], mi.i32s[5]])
                    .with_u32s([mi.u32s[0]])
                    .ptrs((schema.cols.add(col), (&raw const cell).cast_mut()));
                du_op_res(10, &mut vr)?;
                values[k] = vr.u64s[0] as usize;
                p = p.add(len as usize);
            }
            sift_pg_base::host_result!(sift_r3_uniq_key_violation_try(
                index,
                heap,
                values.as_ptr(),
                isnull.as_ptr(),
                true
            ))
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
        *out = ptr::null_mut();
        let res = (|| -> Result<*mut c_void, SiftError> {
            let im = index_meta(index, -1);
            if im.i32s[3] == 0 {
                return Ok(ptr::null_mut());
            }
            let n = im.i32s[1];
            for i in 0..n as usize {
                let mi = index_meta(index, i as i32);
                if !sift_f2_unique_key_exact(mi.u32s[0], mi.u32s[1]) {
                    let mut er = SiftF2DuReq::default()
                        .with_i32s([5])
                        .p(0, mi.p[1])
                        .with_u32s([mi.u32s[0]]);
                    du_op_res(11, &mut er)?;
                }
            }
            let mut ar = SiftF2DuReq::default()
                .with_i32s([0, 5])
                .p(0, sift_r3_mcxt_current())
                .with_u64s([size_of::<UniqueBuild>() as u64]);
            du_op_res(12, &mut ar)?;
            let u = ar.p[1].cast::<UniqueBuild>();
            (*u).heap = heap;
            (*u).index = index;
            key_init(&mut (*u).key, index)?;
            let kb = (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, npart, 2) / 1024) as i32;
            let mut tr = SiftF2DuReq::default().with_i32s([0, (*u).key.n, kb]).ptrs((
                index,
                (*u).key.lt.as_mut_ptr(),
                (*u).key.collation.as_mut_ptr(),
            ));
            tr.p[5] = sort;
            du_op_res(14, &mut tr)?;
            (*u).desc = tr.p[3];
            (*u).sort = tr.p[4];
            (*u).put = tr.p[6];
            Ok(u.cast())
        })();
        let (v, st) = res_to_status(res, err);
        if let Some(u) = v {
            *out = u;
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
        let u = &*u_ptr.cast::<UniqueBuild>();
        if key_has_null(&u.key, isnull) && !u.key.nulls_not_distinct {
            return SiftStatus::Ok;
        }
        let mut r = SiftF2DuReq::default().with_i32s([1, u.key.n]).ptrs((
            u.sort,
            u.put,
            values.cast_mut(),
            isnull.cast_mut(),
        ));
        du_op(14, &mut r, err)
    }
}
pub unsafe fn sift_r3_uniq_build_end_try(
    u_ptr: *mut c_void,
    partial: bool,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let u = &*u_ptr.cast::<UniqueBuild>();
            let mut pr = SiftF2DuReq::default().with_i32s([2]).p(0, u.sort);
            du_op_res(14, &mut pr)?;
            if !partial {
                let make_slot = |desc: *mut c_void| -> Result<*mut c_void, SiftError> {
                    let mut sr = SiftF2DuReq::default().with_i32s([3]).p(0, desc);
                    du_op_res(14, &mut sr)?;
                    Ok(sr.p[1])
                };
                let mut prev = make_slot(u.desc)?;
                let mut cur = make_slot(u.desc)?;
                let loop_res = (|| -> Result<(), SiftError> {
                    loop {
                        let mut gr = SiftF2DuReq::default().with_i32s([4]).ptrs((u.sort, cur));
                        du_op_res(14, &mut gr)?;
                        if gr.i32s[1] == 0 {
                            break;
                        }
                        let mut pi = SiftF2DuReq::default().p(0, prev);
                        du_fast(7, &mut pi);
                        let mut ci = SiftF2DuReq::default().p(0, cur);
                        du_fast(7, &mut ci);
                        if pi.i32s[0] == 0
                            && key_equal(
                                &u.key,
                                pi.p[1].cast(),
                                pi.p[2].cast(),
                                ci.p[1].cast(),
                                ci.p[2].cast(),
                            )?
                        {
                            host_result!(sift_r3_uniq_key_violation_try(
                                u.index,
                                u.heap,
                                ci.p[1].cast(),
                                ci.p[2].cast(),
                                true
                            ))?;
                        }
                        core::mem::swap(&mut prev, &mut cur);
                    }
                    Ok(())
                })();
                crate::storage::l0::uniq::pg::du_drop_fetch_slot(ptr::null_mut(), prev.cast());
                crate::storage::l0::uniq::pg::du_drop_fetch_slot(ptr::null_mut(), cur.cast());
                loop_res?;
            }
            let mut er = SiftF2DuReq::default().with_i32s([5]).ptrs((u.sort, u.put));
            du_op_res(14, &mut er)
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
            let im = index_meta(index, -1);
            let n = im.i32s[1];
            let f = &*f_ptr.cast::<CSiftF2Rel>();
            if im.i32s[3] == 0 || f.nkey < n {
                return Ok(false);
            }
            let mut sr = SiftF2DuReq::default().with_i32s([4]).p(0, index);
            du_op_res(10, &mut sr)?;
            let schema = &*sr.p[1].cast::<CSiftColSchema>();
            for k in 0..n as usize {
                let d = &*schema.cols.add(usize::from(f.key_cols[k]));
                let mi = index_meta(index, k as i32);
                let mut br = SiftF2DuReq::default()
                    .with_i32s([3])
                    .with_u32s([mi.u32s[0]]);
                du_op_res(11, &mut br)?;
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
                    || br.u32s[1] == NUMERICOID
                    || !sift_f2_unique_key_exact(mi.u32s[0], mi.u32s[1])
                {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        let (v, st) = res_to_status(res, err);
        if let Some(ok) = v {
            *out = ok;
        }
        st
    }
}
pub unsafe fn sift_r3_uniq_check_live_self_try(
    heap: *mut HostRel,
    info: *mut c_void,
    tid: *const CItemPointerData,
    skip_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *skip_out = false;
        let mut iir = SiftF2DuReq::default().with_i32s([2]).p(0, info);
        du_fast(8, &mut iir);
        if iir.i32s[2] == 0 {
            return SiftStatus::Ok;
        }
        let mut cand = *tid;
        let mut cr = SiftF2DuReq::default()
            .with_i32s([3])
            .ptrs((heap, &raw mut cand));
        let st = du_op(13, &mut cr, err);
        if st == SiftStatus::Ok && cr.i32s[1] == 0 {
            *skip_out = true;
        }
        st
    }
}
pub fn sift_r3_uniq_index_nkeyatts(index: *mut HostRel) -> c_int {
    index_meta(index, -1).i32s[1]
}
pub fn sift_r3_uniq_index_nulls_not_distinct(index: *mut HostRel) -> bool {
    index_meta(index, -1).i32s[2] != 0
}
