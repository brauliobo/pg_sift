use crate::f2::manifest::col_delta_diff::{
    CSiftF2AttDesc, CSiftF2DiffResult, SiftRsDiffFinishShredArgs, sift_f2_att_diff,
    sift_f2_pred_move, sift_rs_diff_finish_shred,
};
use crate::f2::manifest::fsm::rt_release::release_inner;
use crate::f2::manifest::mf::io::CSiftStructRead;
use crate::f2::manifest::mf::rt_read::{struct_read_end_inner, struct_read_push_inner};
use crate::f2::storage::abi::base::{CExtent, CRelFileLocator};
use crate::f2::storage::abi::consts::{INDEX_MAX_KEYS, SIFT_PRED_BOTH};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::CSiftF2Rel;
use crate::f2::storage::build::du::{buf_page_and_blk, reset_mcxt, unit_to_status};
use crate::f2::storage::meta::plan::sift_col_meta_plan_put_page;
use crate::f2::storage::root::rel::rel::sift_f2_row;
use crate::f2::storage::root::stor::{
    PartitionTier, StorageAccess, StorageMetadata, StoreLayout, stor_globals, stor_mcxt_alloc_zero,
    stor_rel_att, stor_rel_info,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const SIFT_CACHE_CLS_ZONE: c_int = 2;
/* ---- Core f2d hooks (f2_storage_pg_hooks.c) ---- */
pub unsafe fn sift_f2d_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = StorageAccess {
        value: bytes as u64,
        ..StorageAccess::new(0, i32::from(zero), cx.cast())
    };
    if unsafe { r.access(err) } == SiftStatus::Ok {
        r.context.cast()
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_f2d_repalloc_huge(
    p: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = StorageAccess {
        value: bytes as u64,
        ..StorageAccess::new(1, 0, p.cast())
    };
    if unsafe { r.access(err) } == SiftStatus::Ok {
        r.context.cast()
    } else {
        ptr::null_mut()
    }
}
pub fn sift_f2d_top_xact_mcxt() -> *mut HostMemCtx {
    stor_globals().relation.cast()
}
pub unsafe fn sift_f2d_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut r = StorageAccess {
        context: name.cast_mut().cast(),
        ..StorageAccess::new(2, 0, parent.cast())
    };
    if unsafe { r.access(err) } == SiftStatus::Ok {
        r.result.cast()
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_f2d_mcxt_create_exact(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut r = StorageAccess {
        context: name.cast_mut().cast(),
        ..StorageAccess::new(2, 1, parent.cast())
    };
    if unsafe { r.access(err) } == SiftStatus::Ok {
        r.result.cast()
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_f2d_pglz_compress(src: *const c_char, slen: i32, dst: *mut c_char) -> i32 {
    let mut r = StorageMetadata {
        name: dst.cast(),
        ..StorageMetadata::new(1, slen, src.cast_mut().cast())
    };
    unsafe { r.inspect() };
    r.mode
}
pub unsafe fn sift_f2d_pglz_decompress(
    src: *const c_char,
    slen: i32,
    dst: *mut c_char,
    rawsize: i32,
) -> i32 {
    let mut r = StorageMetadata {
        result_code: rawsize,
        name: dst.cast(),
        ..StorageMetadata::new(2, slen, src.cast_mut().cast())
    };
    unsafe { r.inspect() };
    r.mode
}
pub unsafe fn sift_f2d_rel_locator(rel: *mut HostRel, out: *mut CRelFileLocator) {
    let _ = unsafe { stor_rel_info(rel, out.cast()) };
}
pub unsafe fn sift_f2d_rel_nblocks(rel: *mut HostRel) -> u32 {
    unsafe { stor_rel_info(rel, ptr::null_mut()).oid }
}
pub unsafe fn sift_f2d_snap_info(
    snap: *const sift_abi::HostSnap,
    snap_type: &mut c_int,
    xmin: &mut u32,
) {
    let mut r = StorageMetadata::new(4, 0, snap.cast_mut().cast());
    unsafe { r.inspect() };
    *snap_type = r.mode;
    *xmin = r.oid;
}
pub unsafe fn sift_f2d_register_preferred_cbs(
    xact_cb: extern "C" fn(),
    subxact_cb: extern "C" fn(),
) -> Result<(), SiftError> {
    let mut r = StorageAccess {
        context: (subxact_cb as *const ()).cast_mut().cast(),
        ..StorageAccess::new(5, 0, (xact_cb as *const ()).cast_mut().cast())
    };
    unsafe { r.access_result() }
}
pub unsafe fn sift_f2d_xlog_write_packed_try(
    rel: *mut HostRel,
    page_img: *const u8,
    blk_out: &mut u32,
) -> Result<(), SiftError> {
    let mut r = StorageAccess {
        context: page_img.cast_mut().cast(),
        ..StorageAccess::new(6, 0, rel.cast())
    };
    unsafe { r.access_result() }?;
    *blk_out = r.oid;
    Ok(())
}
pub unsafe fn sift_f2d_fsm_release_try(
    rel: *mut HostRel,
    exts: &[CExtent],
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if n <= 0 || exts.is_empty() {
            return SiftStatus::Ok;
        }
        unit_to_status(release_inner(rel, exts, 0), err)
    }
}
pub unsafe fn sift_f2d_meta_upgrade_minor_try(
    rel: *mut HostRel,
    minor: u16,
    bits: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = crate::f2::storage::root::rel::meta::upgrade_minor_inner(rel, minor, bits);
        unit_to_status(res, err)
    }
}
pub fn sift_f2d_format_version() -> c_int {
    crate::f2::storage::root::stor::stor_sift_globals().kind
}
pub unsafe fn sift_f2d_pred_i64_set_try(
    ps: *mut sift_abi::handles::PlanState,
    pred: *const c_void,
    out_ptr: &mut *const i64,
    out_n: &mut u32,
) -> Result<(), SiftError> {
    *out_ptr = ptr::null();
    *out_n = 0;
    let mut r = StorageAccess {
        context: pred.cast_mut().cast(),
        ..StorageAccess::new(6, 0, ps.cast())
    };
    unsafe { r.open_result() }?;
    *out_ptr = r.result.cast();
    *out_n = r.oid;
    Ok(())
}
pub unsafe fn sift_f2d_cache_stats_zone(hit: bool) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 11, result_code: SIFT_CACHE_CLS_ZONE, count: i32::from(hit));
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2d_range_zone_read_try(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    n_out: &mut c_int,
    out_ptr: &mut *mut c_void,
) -> Result<(), SiftError> {
    *n_out = 0;
    *out_ptr = ptr::null_mut();
    let mut r = StorageAccess {
        context: part.cast_mut().cast(),
        ..StorageAccess::new(7, 0, rel.cast())
    };
    unsafe { r.open_result() }?;
    *n_out = r.mode;
    *out_ptr = r.result;
    Ok(())
}
pub unsafe fn sift_f2d_dyn_deserialize_in_try(
    cx: *mut HostMemCtx,
    buf: *const u8,
    len: u64,
    out_ptr: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        *out_ptr = ptr::null_mut();
        let old = { sift_r3_mcxt_current() };
        {
            sift_r3_mcxt_switch(cx.cast())
        };
        let mut r = PartitionTier::new(12, 1, buf.cast_mut().cast());
        r.value = len;
        let result = { r.read_result() };
        {
            sift_r3_mcxt_switch(old)
        };
        result?;
        *out_ptr = r.partition;
        Ok(())
    }
}
pub unsafe fn sift_f2d_xid_snapshot_sees(
    snap: *const sift_abi::HostSnap,
    xid: u32,
    cid: u32,
    is_ins: bool,
) -> bool {
    let mut r = StorageMetadata {
        result_code: i32::from(is_ins),
        oid: xid,
        block: cid,
        ..StorageMetadata::new(5, 2, snap.cast_mut().cast())
    };
    unsafe { r.inspect() };
    r.mode != 0
}
pub unsafe fn sift_f2d_xid_visible_cached(
    cache: *mut c_void,
    xid: u32,
    cid: u32,
    is_ins: bool,
) -> bool {
    let mut r = StorageMetadata {
        result_code: i32::from(is_ins),
        oid: xid,
        block: cid,
        ..StorageMetadata::new(5, 3, cache.cast())
    };
    unsafe { r.inspect() };
    r.mode != 0
}
pub unsafe fn sift_f2d_prefetch_blocks_try(
    rel: *mut HostRel,
    blks: *const u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        context: blks.cast_mut().cast(),
        oid: n,
        ..StorageAccess::new(8, 0, rel.cast())
    };
    unsafe { r.access(err) }
}
pub unsafe fn sift_f2d_mf_write_image_try(
    rel: *mut HostRel,
    blk: u32,
    image: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        context: image.cast_mut().cast(),
        oid: blk,
        ..StorageAccess::new(7, 0, rel.cast())
    };
    unsafe { r.access(err) }
}
pub fn sift_f2d_inval_and_cid(inval_out: &mut u64, cid_out: &mut u32) {
    let g = { stor_globals() };
    *inval_out = g.value;
    *cid_out = g.oid;
}
pub unsafe fn sift_f2d_meta_read_tail_inline_uncached_try(
    rel: *mut HostRel,
    inline_entries: *mut *mut c_void,
    n: *mut c_int,
    tail_buf: *mut u8,
    tail_cap: usize,
    tail_len_out: *mut usize,
    meta_out: *mut u8,
) -> Result<(), SiftError> {
    (|| -> Result<(), SiftError> {
        let mut read = unsafe { core::mem::zeroed::<CSiftStructRead>() };
        struct_read_push_inner(rel, &mut read, true)?;
        struct EndG(*mut CSiftStructRead);
        impl Drop for EndG {
            fn drop(&mut self) {
                let _ = struct_read_end_inner(unsafe { &mut *self.0 });
            }
        }
        let _eg = EndG(&mut read);
        let (pg, _) = { buf_page_and_blk(read.meta) };
        let meta_ptr = unsafe { pg.add(24) };
        let m = unsafe { &*meta_ptr.cast::<sift_f2_manifest::wire::SiftColMetaPageData>() };
        let base_end = size_of::<sift_f2_manifest::wire::SiftColMetaPageData>()
            + if (m.common.compat_flags & sift_f2_wire::caps::SIFT_COMPAT_PACK_OWNERS) != 0 {
                16
            } else {
                0
            }
            + (m.inline_len as usize);
        let struct_size = usize::from(m.common.struct_size);
        if !inline_entries.is_null() && !n.is_null() {
            let mut cr = StorageAccess {
                context: inline_entries.cast(),
                result: n.cast(),
                ..StorageAccess::new(9, 0, pg.cast())
            };
            unsafe { cr.access_result()? };
        }
        let mut tlen: usize = 0;
        if !tail_buf.is_null() && struct_size > base_end {
            let avail = struct_size - base_end;
            if avail <= tail_cap {
                unsafe { ptr::copy_nonoverlapping(meta_ptr.add(base_end), tail_buf, avail) };
                tlen = avail;
            }
        }
        let mut loc = CRelFileLocator {
            spc_oid: 0,
            db_oid: 0,
            rel_number: 0,
        };
        unsafe { sift_f2d_rel_locator(rel, &mut loc) };
        unsafe { sift_col_meta_plan_put_page((&raw const loc), pg) };
        if !tail_len_out.is_null() {
            unsafe { *tail_len_out = tlen };
        }
        unsafe {
            ptr::copy_nonoverlapping(
                meta_ptr,
                meta_out,
                size_of::<sift_f2_manifest::wire::SiftColMetaPageData>(),
            )
        };
        Ok(())
    })()
}
/* ---- vac_sparse & col_delta/diff ---- */
pub unsafe fn sift_r3_vac_scan_block_cb_try(
    callback: *const c_void,
    callback_state: *mut c_void,
    blk: u32,
    out_tids: *mut u64,
    max_out: c_int,
    out_n: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        context: callback_state.cast(),
        ..StorageAccess::new(0, max_out, callback.cast_mut().cast())
    };
    r.oid = blk;
    r.result = out_tids.cast();
    let st = unsafe { r.open(err) };
    if st == SiftStatus::Ok {
        *out_n = r.result_code;
    }
    st
}
pub unsafe fn sift_r3_vac_record_tid_try(
    record: *const c_void,
    arg: *mut c_void,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        context: arg.cast(),
        value: tid,
        ..StorageAccess::new(1, 0, record.cast_mut().cast())
    };
    unsafe { r.open(err) }
}
pub unsafe fn sift_r3_diff_varlena_fast_equal(a: usize, b: usize) -> bool {
    let mut r = sift_pg_base::req!(StorageMetadata; kind: 6, value: a as u64, size: b as u64);
    unsafe { r.inspect() };
    r.mode != 0
}
#[repr(C)]
pub(crate) struct CDiffEnv {
    range: *const c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    f: *mut CSiftF2Rel,
    direct: bool,
    info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    slot: *mut sift_abi::HostSlot,
    pred: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
}
struct DiffShredArgs<'a0> {
    env: &'a0 CDiffEnv,
    rowcxt: *mut HostMemCtx,
    t: *const c_void,
    v: *const usize,
    isnull: *const bool,
    changed: u64,
    cells: *mut crate::f2::manifest::col_delta_types::CSiftCell,
    elem: *mut *mut crate::f2::manifest::col_delta_types::CSiftCell,
}
unsafe fn diff_shred(
    DiffShredArgs {
        env,
        rowcxt,
        t,
        v,
        isnull,
        changed,
        cells,
        elem,
    }: DiffShredArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let natts = { stor_rel_info(env.index, ptr::null_mut()).count } as usize;
        let mut masked = [false; INDEX_MAX_KEYS];
        let mut key = [0u8; 40];
        for a in 0..natts {
            masked[a] = { *isnull.add(a) } || ((changed >> a) & 1) == 0;
        }
        let tid_ptr = { t.byte_add(4) };
        {
            sift_f2_row(
                env.index,
                env.f,
                rowcxt,
                tid_ptr.cast(),
                v.cast(),
                masked.as_ptr(),
                cells,
                elem,
                key.as_mut_ptr(),
            );
        }
        let f = { &*env.f };
        for c in 0..f.ncols as usize {
            if { *f.kinds.add(c) } != SIFT_CELL_STR as i32 {
                continue;
            }
            let g = { *f.parent.add(c) };
            let n = if g < 0 || { (*cells.add(g as usize)).isnull } {
                0i64
            } else {
                (*cells.add(g as usize)).i
            };
            if g < 0 {
                let cell = { &mut *cells.add(c) };
                if !cell.s.is_null() && !cell.isnull && cell.xp.is_null() {
                    let copy = { stor_mcxt_alloc_zero(rowcxt, (cell.slen as usize).max(1))? };
                    {
                        ptr::copy_nonoverlapping(
                            cell.s.cast::<u8>(),
                            copy.cast::<u8>(),
                            cell.slen as usize,
                        )
                    };
                    cell.s = copy.cast();
                }
            }
            for j in 0..n.max(0) as usize {
                let cell = { &mut *(*elem.add(c)).add(j) };
                if !cell.s.is_null() && !cell.isnull && cell.xp.is_null() {
                    let copy = { stor_mcxt_alloc_zero(rowcxt, (cell.slen as usize).max(1))? };
                    {
                        ptr::copy_nonoverlapping(
                            cell.s.cast::<u8>(),
                            copy.cast::<u8>(),
                            cell.slen as usize,
                        )
                    };
                    cell.s = copy.cast();
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_diff_update_try(
    env_ptr: *const CDiffEnv,
    oldt: *const c_void,
    newt: *const c_void,
    res: *mut CSiftF2DiffResult,
) -> Result<(), SiftError> {
    unsafe {
        let env = { &*env_ptr };
        {
            ptr::write_bytes(res, 0, 1)
        };
        let mut ov = [0usize; INDEX_MAX_KEYS];
        let mut nv = [0usize; INDEX_MAX_KEYS];
        let mut on = [false; INDEX_MAX_KEYS];
        let mut nn = [false; INDEX_MAX_KEYS];
        let extract = |tuple: *const c_void,
                       values: &mut [usize; INDEX_MAX_KEYS],
                       nulls: &mut [bool; INDEX_MAX_KEYS]| {
            let mut req = StorageAccess {
                context: tuple.cast_mut().cast(),
                result: (values.as_mut_ptr()).cast(),
                source: (nulls.as_mut_ptr()).cast(),
                ..StorageAccess::new(2, 0, env_ptr.cast_mut().cast())
            };
            { req.open_result() }?;
            Ok::<_, SiftError>(req.mode != 0)
        };
        let old_in = extract(oldt, &mut ov, &mut on)?;
        let new_in = extract(newt, &mut nv, &mut nn)?;
        let pred = sift_f2_pred_move(old_in, new_in);
        {
            (*res).pred = pred
        };
        if pred == SIFT_PRED_BOTH {
            let natts = { stor_rel_info(env.index, ptr::null_mut()).count };
            let mut atts = [CSiftF2AttDesc {
                attlen: 0,
                attbyval: false,
            }; INDEX_MAX_KEYS];
            let mut att_is_jsonb = [false; INDEX_MAX_KEYS];
            for a in 0..natts as usize {
                let ai = { stor_rel_att(env.index, a as i32) };
                atts[a] = CSiftF2AttDesc {
                    attlen: ai.result_code as i16,
                    attbyval: ai.count != 0,
                };
                att_is_jsonb[a] = ai.oid == JSONBOID;
            }
            let changed = { sift_f2_att_diff(&atts[..natts as usize], &ov, &on, &nv, &nn) };
            {
                (*res).nchanged_atts = changed.count_ones() as c_int
            };
            if changed != 0 {
                let mut rcr = StorageAccess::new(11, 0, env.index.cast());
                {
                    rcr.open_result()?
                };
                let rowcxt = rcr.result;
                let f = { &*env.f };
                let nc_n = f.ncols as usize;
                let cell_sz = size_of::<crate::f2::manifest::col_delta_types::CSiftCell>();
                let oc = { stor_mcxt_alloc_zero(rowcxt.cast(), nc_n * cell_sz)? }.cast();
                let nc = { stor_mcxt_alloc_zero(rowcxt.cast(), nc_n * cell_sz)? }.cast();
                let oe = { stor_mcxt_alloc_zero(rowcxt.cast(), nc_n * size_of::<*mut c_void>())? }
                    .cast();
                let ne = { stor_mcxt_alloc_zero(rowcxt.cast(), nc_n * size_of::<*mut c_void>())? }
                    .cast();
                let want = { stor_mcxt_alloc_zero(rowcxt.cast(), nc_n)? }.cast::<bool>();
                let schema = {
                    crate::f2::storage::root::stor::compact_prune::sift_f2d_col_rel_schema(
                        env.index,
                    )
                };
                {
                    diff_shred(DiffShredArgs {
                        env,
                        rowcxt: rowcxt.cast(),
                        t: oldt,
                        v: ov.as_ptr(),
                        isnull: on.as_ptr(),
                        changed,
                        cells: oc,
                        elem: oe,
                    })?;
                    diff_shred(DiffShredArgs {
                        env,
                        rowcxt: rowcxt.cast(),
                        t: newt,
                        v: nv.as_ptr(),
                        isnull: nn.as_ptr(),
                        changed,
                        cells: nc,
                        elem: ne,
                    })?;
                }
                let sc = { &*schema };
                let (cols, want) = {
                    (
                        sift_pg_base::guard::opt_slice(sc.cols, nc_n),
                        sift_pg_base::guard::opt_slice_mut(want, nc_n),
                    )
                };
                for (slot, col) in want.iter_mut().zip(cols) {
                    *slot = ((changed >> (col.attno - 1)) & 1) != 0;
                }
                let fin_res = {
                    use sift_pg_base::guard::opt_slice;
                    sift_rs_diff_finish_shred(SiftRsDiffFinishShredArgs {
                        schema,
                        kinds: opt_slice(f.kinds.cast(), nc_n),
                        parent: opt_slice(f.parent, nc_n),
                        att_is_jsonb: &att_is_jsonb[..natts as usize],
                        key_cols: &f.key_cols[..f.nkey as usize],
                        changed,
                        want,
                        oc: opt_slice(oc, nc_n),
                        oe: opt_slice(oe, nc_n),
                        nc: opt_slice(nc, nc_n),
                        ne: opt_slice(ne, nc_n),
                        out_cx: env.cx.cast(),
                        out: &mut *res,
                    })
                };
                {
                    reset_mcxt(rowcxt.cast())
                };
                fin_res?;
            }
        }
        if !env.direct {
            let mut rr = StorageAccess::new(3, 0, env.estate.cast());
            {
                rr.open_result()?
            };
        }
        Ok(())
    }
}
