//! Unique-index insert, conflict, lookup, and build orchestration in Rust.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2d_storage_ffi::abi::CColValue;
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2d_storage_ffi::f2_cache_ffi::sift_f2_manifest_meta;
use crate::guard::host_try;
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_f2_gp_ffi::du_pg::{
    SiftF2DuReq, du_fast, du_op, du_op_res, res_to_status, reset_mcxt, unit_to_status,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::uniq_ffi::pg_leaf::{
    BTEQUAL_STRATEGY, INDEX_MAX_KEYS, NUMERICOID, R3PublishedProbe, R3Row, R3UniqueBuild,
    R3UniqueInsert, R3UniqueKey, SIFT_BUDGET_MAINT_MEM, SIFT_CELL_INT, SIFT_COLD_DERIVED,
    SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SK_ISNULL, SNAPSHOT_DIRTY, eq_keys, index_meta, item_ptr_eq,
    judge, key_equal, key_has_null, key_hash, key_init, probe_staged, published_plan, registry_key,
    row_has_key, warm_probe,
};
use crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_f2_unique_key_exact;
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CItemPointerData, CUniqConflict, CUniqHits, CUniqKey, CUniqLookup, SIZEOF_PART_TAIL_VIEW,
    SIZEOF_PARTITION_ENTRY, plan_npartitions, plan_partitions, plan_partlists, plan_tails,
    tv_l0_head,
};

pub unsafe fn sift_r3_uniq_insert_state_try(
    index: *mut c_void,
    info: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<*mut c_void, SiftError> {
        let mut ir = SiftF2DuReq::default();
        ir.i32s[0] = 2;
        ir.p[0] = info;
        unsafe { du_fast(8, &mut ir) };
        let mut u = ir.p[1];
        if u.is_null() {
            let ii_cx = ir.p[2];
            let has_exprs = ir.i32s[1] != 0;
            let old = unsafe { sift_r3_mcxt_current() };
            unsafe { sift_r3_mcxt_switch(ii_cx) };
            let init_res = (|| -> Result<*mut c_void, SiftError> {
                let mut ar = SiftF2DuReq::default();
                ar.i32s[0] = 0;
                ar.i32s[1] = 5;
                ar.p[0] = ii_cx;
                ar.u64s[0] = size_of::<R3UniqueInsert>() as u64;
                unsafe { du_op_res(12, &mut ar)? };
                let ui = ar.p[1].cast::<R3UniqueInsert>();
                let mut pcx = SiftF2DuReq::default();
                pcx.i32s[0] = 13;
                pcx.p[0] = ii_cx;
                pcx.p[2] = c"sift unique probe".as_ptr().cast_mut().cast();
                unsafe { du_op_res(1, &mut pcx)? };
                unsafe { (*ui).probe_cx = pcx.p[1] };
                unsafe { key_init(&mut (*ui).k, index)? };
                let estate = if has_exprs {
                    let mut er = SiftF2DuReq::default();
                    er.i32s[0] = 0;
                    er.i32s[1] = 0;
                    unsafe { du_op_res(12, &mut er)? };
                    er.p[1]
                } else {
                    ptr::null_mut()
                };
                unsafe {
                    (*ui).row = R3Row {
                        index,
                        info,
                        estate,
                    };
                }
                Ok(ui.cast())
            })();
            unsafe { sift_r3_mcxt_switch(old) };
            u = init_res?;
            let mut sr = SiftF2DuReq::default();
            sr.i32s[0] = 3;
            sr.p[0] = info;
            sr.p[1] = u;
            unsafe { du_fast(8, &mut sr) };
        }
        Ok(u)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(u) = v {
        unsafe { *out = u };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_uniq_insert_prep_try(
    u_ptr: *mut c_void,
    index: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    skip_null_out: *mut bool,
    hash_out: *mut u32,
    rk_out: *mut CUniqKey,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let u = unsafe { &*u_ptr.cast::<R3UniqueInsert>() };
        let skip = unsafe { key_has_null(&u.k, isnull) } && !u.k.nulls_not_distinct;
        unsafe { *skip_null_out = skip };
        if !skip {
            let h = unsafe { key_hash(&u.k, values, isnull)? };
            unsafe { *hash_out = h };
            unsafe { registry_key(&u.k, index, h, values, isnull, rk_out)? };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_uniq_stage_row_try(
    index: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    heap_tid: *const CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 4;
    r.p[0] = index;
    r.p[1] = values.cast_mut().cast();
    r.p[2] = isnull.cast_mut().cast();
    r.p[3] = heap_tid.cast_mut().cast();
    unsafe { du_op(12, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_uniq_warm_probe_try(
    u_ptr: *mut c_void,
    heap: *mut c_void,
    rk: *const CUniqKey,
    values: *const usize,
    isnull: *const bool,
    allow_cover: bool,
    warm_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let u = unsafe { &mut *u_ptr.cast::<R3UniqueInsert>() };
    let (v, st) = unsafe {
        res_to_status(
            warm_probe(
                &mut u.k,
                &u.row,
                heap,
                rk,
                values,
                isnull,
                allow_cover,
                u.probe_cx,
            ),
            err,
        )
    };
    if let Some(p) = v {
        unsafe { *warm_buf.cast::<R3PublishedProbe>() = p };
    }
    st
}

pub unsafe fn sift_r3_uniq_reset_probe_cx(u_ptr: *mut c_void) {
    let u = unsafe { &*u_ptr.cast::<R3UniqueInsert>() };
    unsafe { reset_mcxt(u.probe_cx) };
}

pub unsafe fn sift_r3_uniq_wait_conflict_try(
    heap: *mut c_void,
    c: *const CUniqConflict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cr = unsafe { &*c };
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 5;
    r.p[0] = heap;
    r.p[1] = (&raw const cr.at).cast_mut().cast();
    r.u32s[0] = cr.xwait;
    r.u32s[1] = cr.token;
    unsafe { du_op(12, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_uniq_find_conflict_try(
    u_ptr: *mut c_void,
    heap: *mut c_void,
    rk: *const CUniqKey,
    values: *const usize,
    isnull: *const bool,
    self_tid: *const CItemPointerData,
    warm_buf: *mut c_void,
    c_out: *mut CUniqConflict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *c_out = CUniqConflict::default() };
    let res = (|| -> Result<(), SiftError> {
        let u = unsafe { &mut *u_ptr.cast::<R3UniqueInsert>() };
        let warm = unsafe { &mut *warm_buf.cast::<R3PublishedProbe>() };
        let c = unsafe { &mut *c_out };
        let self_t = unsafe { *self_tid };
        let mut hits = CUniqHits {
            n: 0,
            _pad: 0,
            hit: ptr::null_mut(),
        };
        unsafe { probe_staged(u.row.index, rk, &mut hits)? };
        let staged_res = (|| -> Result<(), SiftError> {
            let mut dirty = [0u64; 32];
            let mut dr = SiftF2DuReq::default();
            dr.i32s[0] = 0;
            dr.p[0] = dirty.as_mut_ptr().cast();
            unsafe { du_fast(8, &mut dr) };
            let mut br = SiftF2DuReq::default();
            br.i32s[0] = 0;
            br.p[0] = heap;
            unsafe { du_op_res(13, &mut br)? };
            let fetch = br.p[1];
            let slot = br.p[2];
            let loop_res = (|| -> Result<(), SiftError> {
                for i in 0..hits.n as usize {
                    if c.found != 0 {
                        break;
                    }
                    let hit = unsafe { *hits.hit.add(i) };
                    let mut at = hit.tid;
                    while c.found == 0 {
                        let mut fr = SiftF2DuReq::default();
                        fr.i32s[0] = 1;
                        fr.p[0] = fetch;
                        fr.p[1] = (&raw mut at).cast();
                        fr.p[2] = dirty.as_mut_ptr().cast();
                        fr.p[3] = slot;
                        unsafe { du_op_res(13, &mut fr)? };
                        if fr.i32s[1] == 0 {
                            break;
                        }
                        if !item_ptr_eq(self_t, at)
                            && (!hit.external
                                || unsafe { row_has_key(&u.k, &u.row, slot, values, isnull)? })
                        {
                            unsafe { judge(c, dirty.as_mut_ptr().cast(), at, true) };
                        }
                        if fr.i32s[2] == 0 {
                            break;
                        }
                    }
                }
                Ok(())
            })();
            let mut er = SiftF2DuReq::default();
            er.i32s[0] = 2;
            er.p[0] = fetch;
            er.p[1] = slot;
            let _ = unsafe { du_op_res(13, &mut er) };
            loop_res
        })();
        if !hits.hit.is_null() {
            unsafe { sift_host_free(hits.hit.cast()) };
        }
        staged_res?;
        if c.found == 0 {
            let meta = unsafe { sift_f2_manifest_meta(u.row.index) };
            if meta.manifest_version != warm.version || meta.scope_dir_gen != warm.scope_gen {
                *warm = unsafe {
                    warm_probe(
                        &mut u.k, &u.row, heap, rk, values, isnull, false, u.probe_cx,
                    )?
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
                let mut dr = SiftF2DuReq::default();
                dr.i32s[0] = 0;
                dr.p[0] = dirty.as_mut_ptr().cast();
                unsafe { du_fast(8, &mut dr) };
                let mut keys_buf = [0u64; INDEX_MAX_KEYS * 10];
                unsafe { eq_keys(&u.k, values, isnull, keys_buf.as_mut_ptr().cast())? };
                let mut br = SiftF2DuReq::default();
                br.i32s[0] = 0;
                br.p[0] = heap;
                unsafe { du_op_res(13, &mut br)? };
                let fetch_unused = br.p[1];
                let slot = br.p[2];
                let mut sr = SiftF2DuReq::default();
                sr.i32s[0] = 5;
                sr.i32s[1] = u.k.n;
                sr.p[0] = heap;
                sr.p[1] = u.row.index;
                sr.p[2] = dirty.as_mut_ptr().cast();
                sr.p[3] = keys_buf.as_mut_ptr().cast();
                sr.p[4] = plan.cast_mut();
                let scan_res = unsafe { du_op_res(13, &mut sr) };
                if let Err(e) = scan_res {
                    let mut er = SiftF2DuReq::default();
                    er.i32s[0] = 2;
                    er.p[0] = fetch_unused;
                    er.p[1] = slot;
                    let _ = unsafe { du_op_res(13, &mut er) };
                    return Err(e);
                }
                let scan = sr.p[5];
                let scan_loop = (|| -> Result<(), SiftError> {
                    while c.found == 0 {
                        let mut nr = SiftF2DuReq::default();
                        nr.i32s[0] = 6;
                        nr.p[0] = scan;
                        nr.p[1] = slot;
                        unsafe { du_op_res(13, &mut nr)? };
                        if nr.i32s[1] == 0 {
                            break;
                        }
                        let mut tid = CItemPointerData::default();
                        let mut tr = SiftF2DuReq::default();
                        tr.p[0] = slot;
                        tr.p[3] = (&raw mut tid).cast();
                        unsafe { du_fast(7, &mut tr) };
                        if !item_ptr_eq(self_t, tid)
                            && unsafe { row_has_key(&u.k, &u.row, slot, values, isnull)? }
                        {
                            unsafe { judge(c, dirty.as_mut_ptr().cast(), tid, false) };
                        }
                    }
                    Ok(())
                })();
                let mut endr = SiftF2DuReq::default();
                endr.i32s[0] = 7;
                endr.p[0] = scan;
                let _ = unsafe { du_op_res(13, &mut endr) };
                unsafe { super::pg_leaf::du_drop_fetch_slot(fetch_unused, slot) };
                scan_loop?;
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_uniq_key_violation_try(
    index: *mut c_void,
    heap: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    building: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = i32::from(building);
    r.p[0] = index;
    r.p[1] = heap;
    r.p[2] = values.cast_mut().cast();
    r.p[3] = isnull.cast_mut().cast();
    unsafe { du_op(11, &mut r, err) }
}

pub unsafe fn sift_r3_uniq_lookup_try(
    scan: *mut c_void,
    cx: *mut c_void,
    out: *mut CUniqLookup,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let res = (|| -> Result<bool, SiftError> {
        let mut sr = SiftF2DuReq::default();
        sr.i32s[0] = -1;
        sr.p[0] = scan;
        unsafe { du_fast(6, &mut sr) };
        let index = sr.p[1];
        let heap = sr.p[2];
        let snap = sr.p[3];
        let snap_type = sr.i32s[1];
        let want_itup = sr.i32s[2] != 0;
        let nkeys = sr.i32s[3];
        let im = unsafe { index_meta(index, -1) };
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
            let mut kr = SiftF2DuReq::default();
            kr.i32s[0] = i as i32;
            kr.p[0] = scan;
            unsafe { du_fast(6, &mut kr) };
            if kr.i32s[1] != (i as i32) + 1 || kr.i32s[2] != BTEQUAL_STRATEGY {
                return Ok(false);
            }
            isnull[i] = (kr.i32s[3] & SK_ISNULL) != 0;
            values[i] = if isnull[i] { 0 } else { kr.u64s[0] as usize };
        }
        let mut k = unsafe { core::mem::zeroed::<R3UniqueKey>() };
        unsafe { key_init(&mut k, index)? };
        if unsafe { key_has_null(&k, isnull.as_ptr()) } && !k.nulls_not_distinct {
            return Ok(false);
        }
        let mut rk = CUniqKey::default();
        let h = unsafe { key_hash(&k, values.as_ptr(), isnull.as_ptr())? };
        unsafe { registry_key(&k, index, h, values.as_ptr(), isnull.as_ptr(), &mut rk)? };
        unsafe { probe_staged(index, &rk, &mut (*out).hits)? };
        let mut bir = SiftF2DuReq::default();
        bir.i32s[0] = 0;
        bir.i32s[1] = 2;
        bir.p[0] = index;
        unsafe { du_op_res(12, &mut bir)? };
        let info = bir.p[1];
        let mut iir = SiftF2DuReq::default();
        iir.i32s[0] = 2;
        iir.p[0] = info;
        unsafe { du_fast(8, &mut iir) };
        let estate = if iir.i32s[1] != 0 {
            let mut er = SiftF2DuReq::default();
            er.i32s[0] = 0;
            er.i32s[1] = 0;
            unsafe { du_op_res(12, &mut er)? };
            er.p[1]
        } else {
            ptr::null_mut()
        };
        let row = R3Row {
            index,
            info,
            estate,
        };
        let p_res = (|| -> Result<*const c_void, SiftError> {
            let warm = unsafe {
                warm_probe(
                    &mut k,
                    &row,
                    heap,
                    &rk,
                    values.as_ptr(),
                    isnull.as_ptr(),
                    true,
                    cx,
                )?
            };
            unsafe { published_plan(&mut k, &row, heap, &rk, &warm, cx) }
        })();
        if !estate.is_null() {
            let mut fr = SiftF2DuReq::default();
            fr.i32s[0] = 1;
            fr.p[0] = estate;
            let _ = unsafe { du_op_res(12, &mut fr) };
        }
        unsafe { (*out).plan = p_res? };
        Ok(true)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(ok) = v {
        unsafe { *ok_out = ok };
    }
    st
}

pub unsafe fn sift_r3_uniq_order_violation_try(
    heap: *mut c_void,
    index: *mut c_void,
    f_ptr: *const c_void,
    key: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut sr = SiftF2DuReq::default();
        sr.i32s[0] = 4;
        sr.p[0] = index;
        unsafe { du_op_res(10, &mut sr)? };
        let schema = unsafe { &*sr.p[1].cast::<CSiftColSchema>() };
        let f = unsafe { &*f_ptr.cast::<CSiftF2Rel>() };
        let mut values = [0usize; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        let mut p = key;
        let n = unsafe { index_meta(index, -1).i32s[1] } as usize;
        for k in 0..n {
            let mi = unsafe { index_meta(index, k as i32) };
            let col = usize::from(f.key_cols[k]);
            let len = u32::from_ne_bytes(unsafe { *(p.cast::<[u8; 4]>()) });
            p = unsafe { p.add(4) };
            isnull[k] = len == u32::MAX;
            if isnull[k] {
                continue;
            }
            let mut cell = unsafe { core::mem::zeroed::<CColValue>() };
            if unsafe { *f.kinds.add(col) } == SIFT_CELL_INT as i32 {
                cell.v_bits = u64::from_ne_bytes(unsafe { *(p.cast::<[u8; 8]>()) });
            } else {
                cell.v_bits = p as usize as u64;
                cell.len = len;
            }
            let mut vr = SiftF2DuReq::default();
            vr.i32s[0] = 2;
            vr.i32s[1] = mi.i32s[4];
            vr.i32s[2] = mi.i32s[5];
            vr.u32s[0] = mi.u32s[0];
            vr.p[0] = unsafe { schema.cols.add(col).cast() };
            vr.p[1] = (&raw const cell).cast_mut().cast();
            unsafe { du_op_res(10, &mut vr)? };
            values[k] = vr.u64s[0] as usize;
            p = unsafe { p.add(len as usize) };
        }
        host_try(|eb| unsafe {
            sift_r3_uniq_key_violation_try(index, heap, values.as_ptr(), isnull.as_ptr(), true, eb)
        })
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_uniq_build_begin_try(
    heap: *mut c_void,
    index: *mut c_void,
    npart: c_int,
    sort: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let res = (|| -> Result<*mut c_void, SiftError> {
        let im = unsafe { index_meta(index, -1) };
        if im.i32s[3] == 0 {
            return Ok(ptr::null_mut());
        }
        let n = im.i32s[1];
        for i in 0..n as usize {
            let mi = unsafe { index_meta(index, i as i32) };
            if !unsafe { sift_f2_unique_key_exact(mi.u32s[0], mi.u32s[1]) } {
                let mut er = SiftF2DuReq::default();
                er.i32s[0] = 5;
                er.p[0] = mi.p[1];
                er.u32s[0] = mi.u32s[0];
                unsafe { du_op_res(11, &mut er)? };
            }
        }
        let mut ar = SiftF2DuReq::default();
        ar.i32s[0] = 0;
        ar.i32s[1] = 5;
        ar.p[0] = unsafe { sift_r3_mcxt_current() };
        ar.u64s[0] = size_of::<R3UniqueBuild>() as u64;
        unsafe { du_op_res(12, &mut ar)? };
        let u = ar.p[1].cast::<R3UniqueBuild>();
        unsafe {
            (*u).heap = heap;
            (*u).index = index;
            key_init(&mut (*u).key, index)?;
        }
        let kb = (unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, npart, 2) } / 1024) as i32;
        let mut tr = SiftF2DuReq::default();
        tr.i32s[0] = 0;
        tr.i32s[1] = unsafe { (*u).key.n };
        tr.i32s[2] = kb;
        tr.p[0] = index;
        tr.p[1] = unsafe { (*u).key.lt.as_mut_ptr().cast() };
        tr.p[2] = unsafe { (*u).key.collation.as_mut_ptr().cast() };
        tr.p[5] = sort;
        unsafe { du_op_res(14, &mut tr)? };
        unsafe {
            (*u).desc = tr.p[3];
            (*u).sort = tr.p[4];
            (*u).put = tr.p[6];
        }
        Ok(u.cast())
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(u) = v {
        unsafe { *out = u };
    }
    st
}

pub unsafe fn sift_r3_uniq_build_add_try(
    u_ptr: *mut c_void,
    values: *const usize,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let u = unsafe { &*u_ptr.cast::<R3UniqueBuild>() };
    if unsafe { key_has_null(&u.key, isnull) } && !u.key.nulls_not_distinct {
        return SiftStatus::Ok;
    }
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = u.key.n;
    r.p[0] = u.sort;
    r.p[1] = u.put;
    r.p[2] = values.cast_mut().cast();
    r.p[3] = isnull.cast_mut().cast();
    unsafe { du_op(14, &mut r, err) }
}

pub unsafe fn sift_r3_uniq_build_end_try(
    u_ptr: *mut c_void,
    partial: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let u = unsafe { &*u_ptr.cast::<R3UniqueBuild>() };
        let mut pr = SiftF2DuReq::default();
        pr.i32s[0] = 2;
        pr.p[0] = u.sort;
        unsafe { du_op_res(14, &mut pr)? };
        if !partial {
            let make_slot = |desc: *mut c_void| -> Result<*mut c_void, SiftError> {
                let mut sr = SiftF2DuReq::default();
                sr.i32s[0] = 3;
                sr.p[0] = desc;
                unsafe { du_op_res(14, &mut sr)? };
                Ok(sr.p[1])
            };
            let mut prev = make_slot(u.desc)?;
            let mut cur = make_slot(u.desc)?;
            let loop_res = (|| -> Result<(), SiftError> {
                loop {
                    let mut gr = SiftF2DuReq::default();
                    gr.i32s[0] = 4;
                    gr.p[0] = u.sort;
                    gr.p[1] = cur;
                    unsafe { du_op_res(14, &mut gr)? };
                    if gr.i32s[1] == 0 {
                        break;
                    }
                    let mut pi = SiftF2DuReq::default();
                    pi.p[0] = prev;
                    unsafe { du_fast(7, &mut pi) };
                    let mut ci = SiftF2DuReq::default();
                    ci.p[0] = cur;
                    unsafe { du_fast(7, &mut ci) };
                    if pi.i32s[0] == 0
                        && unsafe {
                            key_equal(
                                &u.key,
                                pi.p[1].cast(),
                                pi.p[2].cast(),
                                ci.p[1].cast(),
                                ci.p[2].cast(),
                            )?
                        }
                    {
                        host_try(|eb| unsafe {
                            sift_r3_uniq_key_violation_try(
                                u.index,
                                u.heap,
                                ci.p[1].cast(),
                                ci.p[2].cast(),
                                true,
                                eb,
                            )
                        })?;
                    }
                    core::mem::swap(&mut prev, &mut cur);
                }
                Ok(())
            })();
            unsafe {
                super::pg_leaf::du_drop_fetch_slot(ptr::null_mut(), prev);
                super::pg_leaf::du_drop_fetch_slot(ptr::null_mut(), cur);
            }
            loop_res?;
        }
        let mut er = SiftF2DuReq::default();
        er.i32s[0] = 5;
        er.p[0] = u.sort;
        er.p[1] = u.put;
        unsafe { du_op_res(14, &mut er) }
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_uniq_order_matches_try(
    index: *mut c_void,
    f_ptr: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<bool, SiftError> {
        let im = unsafe { index_meta(index, -1) };
        let n = im.i32s[1];
        let f = unsafe { &*f_ptr.cast::<CSiftF2Rel>() };
        if im.i32s[3] == 0 || f.nkey < n {
            return Ok(false);
        }
        let mut sr = SiftF2DuReq::default();
        sr.i32s[0] = 4;
        sr.p[0] = index;
        unsafe { du_op_res(10, &mut sr)? };
        let schema = unsafe { &*sr.p[1].cast::<CSiftColSchema>() };
        for k in 0..n as usize {
            let d = unsafe { &*schema.cols.add(usize::from(f.key_cols[k])) };
            let mi = unsafe { index_meta(index, k as i32) };
            let mut br = SiftF2DuReq::default();
            br.i32s[0] = 3;
            br.u32s[0] = mi.u32s[0];
            unsafe { du_op_res(11, &mut br)? };
            let path_first = if d.path.is_null() {
                0
            } else {
                unsafe { *(d.path as *const u8) }
            };
            if d.attno != (k as i16) + 1
                || path_first != 0
                || d.lane != 0
                || d.kind != SIFT_COLK_SCALAR
                || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) != 0
                || br.u32s[1] == NUMERICOID
                || !unsafe { sift_f2_unique_key_exact(mi.u32s[0], mi.u32s[1]) }
            {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(ok) = v {
        unsafe { *out = ok };
    }
    st
}

pub unsafe fn sift_r3_uniq_check_live_self_try(
    heap: *mut c_void,
    info: *mut c_void,
    tid: *const CItemPointerData,
    skip_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *skip_out = false };
    let mut iir = SiftF2DuReq::default();
    iir.i32s[0] = 2;
    iir.p[0] = info;
    unsafe { du_fast(8, &mut iir) };
    if iir.i32s[2] == 0 {
        return SiftStatus::Ok;
    }
    let mut cand = unsafe { *tid };
    let mut cr = SiftF2DuReq::default();
    cr.i32s[0] = 3;
    cr.p[0] = heap;
    cr.p[1] = (&raw mut cand).cast();
    let st = unsafe { du_op(13, &mut cr, err) };
    if st == SiftStatus::Ok && cr.i32s[1] == 0 {
        unsafe { *skip_out = true };
    }
    st
}

pub unsafe fn sift_r3_uniq_index_nkeyatts(index: *mut c_void) -> c_int {
    unsafe { index_meta(index, -1).i32s[1] }
}

pub unsafe fn sift_r3_uniq_index_nulls_not_distinct(index: *mut c_void) -> bool {
    unsafe { index_meta(index, -1).i32s[2] != 0 }
}

#[allow(dead_code)]
fn _keep_c_char_import(_: *const c_char) {}
