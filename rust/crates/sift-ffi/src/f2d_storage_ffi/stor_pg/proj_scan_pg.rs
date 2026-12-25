//! Pure-Rust projection AM and projection scan orchestration, replacing
//! `src/host_pg/f2_storage_pg_proj_am.c` and `src/host_pg/f2_storage_pg_proj_scan.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{FROZEN_XID, INVALID_BLOCK_NUMBER};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::f2_proj::{CSiftProjPartSpec, CSiftProjSpec};
use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::new_gen_inner;
use crate::f2_part_l0_ffi::rowbuf_sort::sift_rowbuf_sort;
use crate::f2_storage::key_marks::{SiftKeyMarksC, sift_key_marks_open};
use crate::f2_storage::key_plan_probe::{sift_key_marks_spans, sift_key_span_capacity};
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::f2c_preagg_derived_ffi::derived_budget::sift_derived_progress_carried;
use crate::f2c_preagg_derived_ffi::derived_ledger_api::{
    sift_derived_append, sift_derived_append_carried, sift_derived_lower, sift_derived_next_record,
};
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{CDerivedBase, CDerivedPredicate};
use crate::f2d_storage_ffi::abi::{CGranuleDesc, CPartDesc};
use crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_compact_lineage_read_for_ledger;
use crate::f2d_storage_ffi::granule_abi::{CExcReader, CGranuleView, CStrCell};
use crate::f2d_storage_ffi::granule_codes_ffi::sift_rs_granule_point_strs;
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in,
    sift_rs_granule_ints, sift_rs_granule_open_part, sift_rs_granule_point_f8,
    sift_rs_granule_point_ints, sift_rs_granule_tags, sift_rs_granule_tids_head,
};
use crate::f2d_storage_ffi::stor_pg::hooks::sift_f2d_alloc_huge;
use crate::f2d_storage_ffi::stor_pg::proj_pg::ProjBuildSpec;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op_res, stor_mcxt_alloc_zero, stor_mcxt_create, stor_mcxt_delete,
    stor_rel_info, stor_store_info,
};
use crate::guard::host_try;
use crate::r3_core_ffi::memtrack::sift_mem_release_os;
use crate::r3_f2_fm_ffi::fsm_release_guard::sift_rs_uncommitted_guard_track_part;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::{
    sift_dv_find, sift_dv_granule, sift_r3_dv_read_stream,
};
use crate::r3_f2_gp_ffi::du_pg::{
    SiftF2DuReq, du_op_res, res_to_status, reset_mcxt, unit_to_status,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{sift_part_section, sift_r3_part_read_section};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::{sift_f2d_dv_cursor_find, sift_f2d_dv_cursor_init};
use crate::r3_f2_gp_ffi::granule_abi::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, sift_r3_mcxt_current, sift_r3_mcxt_switch,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::part_ngranules;
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_read_granule_into;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_stream::{
    sift_r3_part_rows_writer_append, sift_r3_part_rows_writer_finish, sift_r3_part_rows_writer_open,
};
use crate::r3_f2_gp_ffi::proj_ffi::am::sift_rs_proj_merge_lineage_ok;
use crate::r3_f2_gp_ffi::proj_ffi::{
    R3ProjCursor, sift_proj_cursor_columns, sift_proj_cursor_remap, sift_rs_proj_cursor_open,
};
use crate::r3_f2_gp_ffi::proj_scan_ffi::{
    sift_rs_proj_mark_read_columns, sift_rs_proj_window_rows,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::{
    sift_r3_row_key, sift_r3_rowbuf_add_granule_ex,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::cluster_run::sift_r3_rowbuf_cluster_ex;
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CCell, CPartSpec, CRowBuf, sift_r3_rowbuf_add, sift_r3_rowbuf_new_named, sift_rowbuf_cell,
    sift_rowbuf_free, sift_rowbuf_rows,
};
use crate::r3_f2_gp_ffi::{corrupt_err, scope_alloc};
use crate::r3_f2_pc_ffi::compact_lineage::CSiftCompactLineageView;
use crate::r3_f2_pc_ffi::pg_rs_call_out;

const SIFT_PROJ_MAX_COLS: usize = 32;
pub(super) const SIFT_PROJ_LAYOUT_MAX: usize = 4 * SIFT_PROJ_MAX_COLS + 2;
const SIFT_PROJ_PART_ID: u32 = 1;
const SIFT_PROJ_SEC_KEY_MARKS: u16 = 0x020D;
const SIFT_MAX_PART_LEVEL: u8 = 2;
const SIFT_TIER_WARM_L1: c_int = 2;
const SIFT_TIER_COLD_L2: c_int = 3;
const SIFT_DERIVED_HAS_WHERE_EXC: u32 = 2;
pub(super) const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;

#[repr(C)]
pub struct SiftProjRead {
    pub rel: *mut c_void,
    pub part: *mut c_void,
    pub dir: *mut CGranuleDesc,
    pub dv: *mut c_void,
    pub marks: SiftKeyMarksC,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CDvCursor {
    gran: *const c_void,
    pos: u32,
}

#[repr(C)]
struct R3ProjIo {
    view: CGranuleView,
    dgc: CDvCursor,
}

unsafe fn rowbuf_new_in_cx(
    gcx: *mut c_void,
    spec: *const CPartSpec,
) -> Result<*mut CRowBuf, SiftError> {
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(gcx) };
    let mut rb: *mut CRowBuf = ptr::null_mut();
    let r = host_try(|eb| unsafe {
        sift_r3_rowbuf_new_named(spec, c"sift f2 rowbuf".as_ptr(), &mut rb, eb)
    });
    unsafe { sift_r3_mcxt_switch(old) };
    r?;
    Ok(rb)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pa_flush_rows_try(
    index: *mut c_void,
    layout_ptr: *const c_void,
    source_ptr: *const c_void,
    rows: *mut c_void,
    writer_slot: *mut *mut c_void,
    part_gen_slot: *mut u64,
    budget: u64,
    new_rows_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let layout = unsafe { &*layout_ptr.cast::<CSiftProjPartSpec>() };
        let spec: *const CPartSpec = (&raw const layout.spec).cast();
        let src_level = unsafe { *source_ptr.cast::<u8>().add(8) };
        let tier = if src_level >= SIFT_MAX_PART_LEVEL {
            SIFT_TIER_COLD_L2
        } else {
            SIFT_TIER_WARM_L1
        };
        let old = unsafe { sift_r3_mcxt_current() };
        let write_cx = unsafe { stor_mcxt_create(old, c"sift projection write".as_ptr(), 0)? };
        unsafe { sift_r3_mcxt_switch(write_cx) };
        let inner = (|| -> Result<(), SiftError> {
            if unsafe { (*writer_slot).is_null() } {
                unsafe { sift_r3_mcxt_switch(old) };
                let pgen = new_gen_inner(index, 1)?;
                unsafe { *part_gen_slot = pgen };
                let mut w = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_r3_part_rows_writer_open(
                        index,
                        SIFT_PROJ_PART_ID,
                        pgen,
                        u16::from(src_level),
                        tier,
                        &mut w,
                        eb,
                    )
                })?;
                unsafe {
                    *writer_slot = w.cast();
                    sift_r3_mcxt_switch(write_cx);
                }
            }
            unsafe { sift_rowbuf_sort(rows.cast(), spec.cast()) };
            let mut moved = false;
            host_try(|eb| unsafe {
                sift_r3_rowbuf_cluster_ex(
                    rows.cast(),
                    spec,
                    tier,
                    ptr::null_mut(),
                    ptr::null(),
                    true,
                    ptr::null_mut(),
                    &mut moved,
                    eb,
                )
            })?;
            let mut col_in = [0u64; SIFT_PROJ_LAYOUT_MAX * 12];
            let mut r = unsafe { sift_rowbuf_rows(rows.cast(), col_in.as_mut_ptr().cast(), spec) };
            r.bulk_tail = true;
            host_try(|eb| unsafe {
                sift_r3_part_rows_writer_append((*writer_slot).cast(), (&raw const r).cast(), eb)
            })?;
            Ok(())
        })();
        unsafe {
            sift_r3_mcxt_switch(old);
            stor_mcxt_delete(write_cx);
        }
        inner?;
        unsafe { sift_rowbuf_free(rows.cast()) };
        let mut nr: *mut CRowBuf = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_rowbuf_new_named(spec, c"sift f2 rowbuf".as_ptr(), &mut nr, eb)
        })?;
        unsafe {
            *new_rows_out = nr.cast();
            sift_mem_release_os(budget as usize);
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pa_write_setup_try(
    heap: *mut c_void,
    index: *mut c_void,
    base_ptr: *const c_void,
    layout_ptr: *const c_void,
    part_ptr: *const c_void,
    part_id: u32,
    build_ptr: *mut c_void,
    cursor_out: *mut *mut c_void,
    pred_out: *mut *mut c_void,
    source_out: *mut *mut c_void,
    want_out: *mut *mut bool,
    ncols_out: *mut c_int,
    kinds_out: *mut *const c_int,
    budget_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let base = unsafe { &*base_ptr.cast::<CDerivedBase>() };
        let layout = unsafe { &*layout_ptr.cast::<CSiftProjPartSpec>() };
        let s0 = unsafe { stor_store_info(base.store.cast(), 0) };
        let s1 = unsafe { stor_store_info(base.store.cast(), 1) };
        let base_spec = s1.p[3].cast::<CPartSpec>();
        let src = scope_alloc(size_of::<CPartDesc>(), false)?.cast::<CPartDesc>();
        unsafe { *src = *part_ptr.cast::<CPartDesc>() };
        if (u32::from(unsafe { (*src).flags }) & SIFT_PART_FLAG_DV_SETTLED) == 0 {
            unsafe {
                (*src).dv_blk = INVALID_BLOCK_NUMBER;
                *src.cast::<u8>().add(64).cast::<u64>() = 0;
            }
        }
        let pred = scope_alloc(size_of::<CDerivedPredicate>(), true)?.cast::<CDerivedPredicate>();
        let mut pr = SiftF2StorReq::default();
        pr.i32s[0] = 6;
        pr.i32s[1] = 3;
        pr.p[0] = heap;
        pr.p[1] = index;
        pr.p[2] = pred.cast();
        unsafe { st_op_res(7, &mut pr)? };
        let mut remap: *mut c_void = ptr::null_mut();
        if s0.i32s[4] != 0 {
            let mut opart: *mut c_void = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_r3_part_open_desc(base.rel, part_ptr.cast(), part_id, &mut opart, eb)
            })?;
            let mut rmr = SiftF2StorReq::default();
            rmr.i32s[0] = 2;
            rmr.p[0] = base.rel;
            rmr.p[1] = base.store.cast();
            rmr.p[2] = opart;
            unsafe { st_op_res(3, &mut rmr)? };
            remap = rmr.u64s[0] as usize as *mut c_void;
        }
        let mut cur: *mut R3ProjCursor = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_rs_proj_cursor_open(
                base.rel,
                src.cast(),
                part_id,
                base_spec.cast(),
                false,
                &mut cur,
                eb,
            )
        })?;
        let mut want: *mut bool = ptr::null_mut();
        if !remap.is_null() {
            unsafe { sift_proj_cursor_remap(cur, remap) };
        } else {
            let b_ncols = unsafe { (*base_spec).ncols } as usize;
            want = scope_alloc(b_ncols.max(1), true)?.cast::<bool>();
            let mut lay_leaves = [0i16; SIFT_PROJ_LAYOUT_MAX];
            for i in 0..layout.nlay as usize {
                lay_leaves[i] = layout.lay[i].leaf;
            }
            let indkey = if base.rel == heap {
                ptr::null()
            } else {
                unsafe { stor_rel_info(base.rel, ptr::null_mut()).p[2].cast::<i16>() }
            };
            let leaf_attno = s0.p[6].cast::<i16>();
            for c in 0..s0.i32s[1] as usize {
                let mut att = i32::from(unsafe { *leaf_attno.add(c) });
                if !indkey.is_null() && att > 0 {
                    att = i32::from(unsafe { *indkey.add((att - 1) as usize) });
                }
                if att > 0 {
                    let mut br = SiftF2StorReq::default();
                    br.i32s[0] = 5;
                    br.i32s[1] = 7;
                    br.i32s[2] = att - FIRST_LOW_INVALID_HEAP_ATT;
                    br.p[0] = unsafe { (*pred).attrs };
                    unsafe { st_fast(1, &mut br) };
                    if br.i32s[1] != 0 {
                        unsafe { *want.add(c) = true };
                    }
                }
            }
            let _ = unsafe {
                sift_rs_proj_mark_read_columns(
                    lay_leaves.as_ptr(),
                    layout.nlay,
                    (*base_spec).parent,
                    s0.i32s[1],
                    want,
                    ptr::null_mut(),
                )
            };
            unsafe { sift_proj_cursor_columns(cur, want) };
        }
        let bpref = unsafe { &*build_ptr.cast::<SiftDerivedBuildPrefix>() };
        unsafe {
            *source_out = src.cast();
            *pred_out = pred.cast();
            *cursor_out = cur.cast();
            *want_out = want;
            *ncols_out = layout.spec.ncols;
            *kinds_out = layout.spec.kinds.cast();
            *budget_out = (bpref.budget / 2).max(65_536);
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pa_eval_row_try(
    pred: *mut c_void,
    base: *const c_void,
    spec_ptr: *const c_void,
    layout_ptr: *const c_void,
    build_ptr: *mut c_void,
    rb_ptr: *const c_void,
    row: c_int,
    pass_out: *mut bool,
    where_exc_out: *mut bool,
    tid_out: *mut u64,
    key_out: *mut u8,
    cells_out: *mut CCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        unsafe {
            *where_exc_out = false;
            (*build_ptr.cast::<SiftDerivedBuildPrefix>()).base_rows_rescanned += 1;
        }
        let mut pr = SiftF2StorReq::default();
        pr.i32s[0] = 6;
        pr.i32s[1] = 4;
        pr.i32s[3] = row;
        pr.p[0] = pred;
        pr.p[1] = base.cast_mut();
        pr.p[2] = rb_ptr.cast_mut();
        unsafe { st_op_res(7, &mut pr)? };
        let pass = pr.i32s[2] != 0;
        unsafe { *pass_out = pass };
        if !pass {
            unsafe { *where_exc_out = pr.i32s[4] != 0 };
        } else {
            let layout = unsafe { &*layout_ptr.cast::<CSiftProjPartSpec>() };
            let spec = unsafe { &*spec_ptr.cast::<CSiftProjSpec>() };
            let rb = unsafe { &*rb_ptr.cast::<CRowBuf>() };
            for i in 0..layout.nlay as usize {
                unsafe {
                    *cells_out.add(i) = sift_rowbuf_cell(rb, i32::from(layout.lay[i].leaf), row);
                }
            }
            let mut exc = false;
            for k in 0..spec.nkeys as usize {
                exc |= unsafe { (*cells_out.add(k)).tag } != 0;
            }
            let tid = unsafe { *rb.tid.add(row as usize) };
            unsafe {
                *where_exc_out = exc;
                *tid_out = tid;
            }
            host_try(|eb| unsafe {
                sift_r3_row_key(
                    (&raw const layout.spec).cast(),
                    cells_out,
                    tid,
                    true,
                    key_out,
                    eb,
                )
            })?;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pa_write_finish_try(
    build_ptr: *mut c_void,
    part_ptr: *const c_void,
    source_ptr: *const c_void,
    part_writer: *mut c_void,
    part_gen: u64,
    part_id: u32,
    where_exc: bool,
    pred: *mut c_void,
    want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let src = unsafe { &*source_ptr.cast::<CPartDesc>() };
        let part = unsafe { &*part_ptr.cast::<CPartDesc>() };
        let src_ndead = unsafe { *source_ptr.cast::<u8>().add(64).cast::<u64>() } as u32;
        let mut rec = unsafe { core::mem::zeroed::<SiftDerivedRecord>() };
        rec.link.src_dv_gen = if src.dv_blk != INVALID_BLOCK_NUMBER {
            src.dv_gen
        } else {
            0
        };
        rec.link.src_ndead = src_ndead;
        rec.link.flags = if where_exc {
            SIFT_DERIVED_HAS_WHERE_EXC
        } else {
            0
        };
        if !part_writer.is_null() {
            rec.link.src_gen = src.part_gen;
            rec.link.derived_gen = part_gen;
            let mut pd = unsafe { core::mem::zeroed::<CPartDesc>() };
            host_try(|eb| unsafe {
                sift_r3_part_rows_writer_finish(part_writer.cast(), &mut pd, eb)
            })?;
            unsafe {
                ptr::copy_nonoverlapping(
                    (&raw const pd).cast::<u8>(),
                    (&raw mut rec.part).cast::<u8>(),
                    312,
                )
            };
            let guard = unsafe {
                build_ptr
                    .cast::<u8>()
                    .add(size_of::<SiftDerivedBuildPrefix>())
                    .cast()
            };
            host_try(|eb| unsafe {
                sift_rs_uncommitted_guard_track_part(
                    guard,
                    (&raw const rec.part).cast(),
                    part_id,
                    eb,
                )
            })?;
        } else {
            rec.link.src_gen = part.part_gen;
        }
        unsafe { sift_derived_append(build_ptr.cast(), &rec) };
        let mut er = SiftF2StorReq::default();
        er.i32s[0] = 6;
        er.i32s[1] = 5;
        er.p[0] = pred;
        unsafe { st_op_res(7, &mut er)? };
        unsafe {
            sift_host_free(pred);
            sift_host_free(source_ptr.cast_mut());
            if !want.is_null() {
                sift_host_free(want.cast());
            }
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

/* ---- `proj_ffi/mod.rs` scan hooks + `sift_proj_read_open` ---- */

unsafe fn proj_read_open_inner(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
) -> Result<*mut SiftProjRead, SiftError> {
    let read = scope_alloc(size_of::<SiftProjRead>(), true)?.cast::<SiftProjRead>();
    let mut part: *mut c_void = ptr::null_mut();
    host_try(|eb| unsafe { sift_r3_part_open_desc(rel, d, part_id, &mut part, eb) })?;
    let mut gr = SiftF2DuReq::default();
    gr.i32s[0] = 12;
    gr.p[0] = rel;
    gr.p[1] = part;
    unsafe { du_op_res(1, &mut gr)? };
    let dir = gr.p[1].cast::<CGranuleDesc>();
    let mut dv: *mut c_void = ptr::null_mut();
    if unsafe { (*d).dv_blk } != INVALID_BLOCK_NUMBER {
        let ng = unsafe { part_ngranules(part) };
        let mut grows = vec![0u16; ng.max(1) as usize];
        for g in 0..ng as usize {
            grows[g] = unsafe { (*dir.add(g)).nrows };
        }
        let mut dv_typed = ptr::null_mut();
        let mut slen: u32 = 0;
        host_try(|eb| unsafe {
            sift_r3_dv_read_stream(rel, d, grows.as_ptr(), &mut slen, &mut dv_typed, eb)
        })?;
        dv = dv_typed.cast();
    }
    unsafe {
        (*read).rel = rel;
        (*read).part = part;
        (*read).dir = dir;
        (*read).dv = dv;
    }
    Ok(read)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_read_open(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
) -> *mut SiftProjRead {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(proj_read_open_inner(rel, d, part_id), eb);
            if let Some(p) = v {
                *out = p;
            }
            st
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_proj_cursor_init_pg_try(
    rel: *mut c_void,
    d: *const c_void,
    part_id: u32,
    read_in: *mut c_void,
    read_out: *mut *mut c_void,
    owned_out: *mut *mut c_void,
    gcx_out: *mut *mut c_void,
    io_out: *mut *mut c_void,
    ng_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let cur = unsafe { sift_r3_mcxt_current() };
        if read_in.is_null() {
            let cx = unsafe { stor_mcxt_create(cur, c"sift proj part".as_ptr(), 0)? };
            unsafe { sift_r3_mcxt_switch(cx) };
            let r = (|| -> Result<(), SiftError> {
                let rd = unsafe { proj_read_open_inner(rel, d.cast(), part_id)? };
                let gcx = unsafe { stor_mcxt_create(cx, c"sift proj granule".as_ptr(), 0)? };
                let io = unsafe { stor_mcxt_alloc_zero(cx, size_of::<R3ProjIo>())? };
                unsafe {
                    *read_out = rd.cast();
                    *gcx_out = gcx;
                    *io_out = io;
                    *owned_out = cx;
                }
                Ok(())
            })();
            unsafe { sift_r3_mcxt_switch(cur) };
            r?;
        } else {
            let gcx = unsafe { stor_mcxt_create(cur, c"sift proj granule".as_ptr(), 0)? };
            let io = scope_alloc(size_of::<R3ProjIo>(), true)?;
            unsafe {
                *read_out = read_in;
                *owned_out = ptr::null_mut();
                *gcx_out = gcx;
                *io_out = io;
            }
        }
        let rd = unsafe { &*(*read_out).cast::<SiftProjRead>() };
        unsafe { *ng_out = part_ngranules(rd.part) };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_proj_seek_try(
    read_ptr: *mut c_void,
    ks: *const c_void,
    plan: *const c_void,
    spans_out: *mut *mut [u32; 2],
    nspans_out: *mut c_int,
    ng_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let read = unsafe { &mut *read_ptr.cast::<SiftProjRead>() };
    let ng = unsafe { part_ngranules(read.part) };
    unsafe {
        *found_out = false;
        *spans_out = ptr::null_mut();
        *nspans_out = 0;
        *ng_out = ng;
    }
    let res = (|| -> Result<(), SiftError> {
        if unsafe { sift_part_section(read.part, SIFT_PROJ_SEC_KEY_MARKS) }.is_null() {
            return Ok(());
        }
        let cap = unsafe { sift_key_span_capacity(plan.cast(), ng) };
        if read.marks.base.is_null() {
            let mut cr = SiftF2StorReq::default();
            cr.i32s[0] = 2;
            cr.i32s[1] = 4;
            cr.p[0] = read_ptr;
            unsafe { st_op_res(1, &mut cr)? };
            let old = unsafe { sift_r3_mcxt_current() };
            unsafe { sift_r3_mcxt_switch(cr.p[2]) };
            let mut len: u64 = 0;
            let mut blob: *mut c_void = ptr::null_mut();
            let sres = host_try(|eb| unsafe {
                sift_r3_part_read_section(
                    read.rel,
                    read.part,
                    SIFT_PROJ_SEC_KEY_MARKS,
                    &mut len,
                    &mut blob,
                    eb,
                )
            });
            unsafe { sift_r3_mcxt_switch(old) };
            sres?;
            let merr = unsafe { sift_key_marks_open(blob, len, ks.cast(), ng, &mut read.marks) };
            if !merr.is_null() {
                let s = unsafe { CStr::from_ptr(merr) }.to_string_lossy();
                return Err(corrupt_err(format!("{s}.")));
            }
        }
        let sp =
            scope_alloc((cap.max(1) as usize) * size_of::<[u32; 2]>(), false)?.cast::<[u32; 2]>();
        let ns = unsafe { sift_key_marks_spans(&read.marks, plan.cast(), sp) };
        unsafe {
            *spans_out = sp;
            *nspans_out = ns;
            *found_out = true;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_proj_open_granule_try(
    read_ptr: *mut c_void,
    gcx: *mut c_void,
    io_ptr: *mut c_void,
    want: *const bool,
    g: u32,
    gn_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let read = unsafe { &*read_ptr.cast::<SiftProjRead>() };
        let io = unsafe { &mut *io_ptr.cast::<R3ProjIo>() };
        let gd = unsafe { &*read.dir.add(g as usize) };
        unsafe { reset_mcxt(gcx) };
        let old = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_mcxt_switch(gcx) };
        let r = (|| -> Result<(), SiftError> {
            let mut eb = SiftErrBuf::zeroed();
            let rec =
                unsafe { sift_f2d_alloc_huge(gcx.cast(), gd.data_len as usize, false, &mut eb) };
            if rec.is_null() {
                return Err(crate::r3_f2_gp_ffi::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            host_try(|eb| unsafe {
                sift_r3_part_read_granule_into(read.rel, read.part, g, want, gd, rec.cast(), eb)
            })?;
            host_try(|eb| unsafe {
                sift_rs_granule_open_part(
                    read.rel,
                    read.part,
                    rec.cast(),
                    gd.data_len,
                    gd,
                    &mut io.view,
                    eb,
                )
            })?;
            Ok(())
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        r?;
        let dvg: *const crate::r3_f2_gp_ffi::delvec_ffi::CDvGran = if read.dv.is_null() {
            ptr::null()
        } else {
            unsafe { sift_dv_granule(read.dv.cast(), g) }
        };
        unsafe {
            sift_f2d_dv_cursor_init((&raw mut io.dgc).cast(), dvg.cast());
            *gn_out = gd.nrows;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

unsafe fn proj_add_window(
    v: &CGranuleView,
    spec: &CPartSpec,
    want: *const bool,
    rb: *mut CRowBuf,
    lo: usize,
    hi: usize,
) -> Result<(), SiftError> {
    let old = unsafe { sift_r3_mcxt_current() };
    let tmp = unsafe { stor_mcxt_create(old, c"sift proj window".as_ptr(), 0)? };
    unsafe { sift_r3_mcxt_switch(tmp) };
    let nc = spec.ncols as usize;
    let mut ers = vec![unsafe { core::mem::zeroed::<CExcReader>() }; nc];
    let res = (|| -> Result<(), SiftError> {
        let m = hi - lo;
        let rows: Vec<u16> = (lo..hi).map(|x| x as u16).collect();
        let mut tids = vec![0u64; hi];
        host_try(|eb| unsafe { sift_rs_granule_tids_head(v, hi as c_int, tids.as_mut_ptr(), eb) })?;
        let nrows_g = usize::from(unsafe { (*v.hdr).nrows });
        let mut ci: Vec<Vec<i64>> = vec![Vec::new(); nc];
        let mut cf: Vec<Vec<f64>> = vec![Vec::new(); nc];
        let mut cs: Vec<Vec<CStrCell>> = vec![Vec::new(); nc];
        let mut cn: Vec<Vec<bool>> = vec![Vec::new(); nc];
        let mut ct: Vec<Vec<u8>> = vec![Vec::new(); nc];
        for k in 0..nc {
            if !want.is_null() && !unsafe { *want.add(k) } {
                continue;
            }
            cn[k] = vec![false; m];
            ct[k] = vec![0u8; nrows_g];
            let mut ntags: c_int = 0;
            host_try(|eb| unsafe {
                sift_rs_granule_tags(v, k as c_int, ct[k].as_mut_ptr(), &mut ntags, eb)
            })?;
            let kind = (unsafe { *spec.kinds.add(k) }) as u32;
            let (col, rp, mp, np) = (k as c_int, rows.as_ptr(), m as u16, cn[k].as_mut_ptr());
            if kind == SIFT_CELL_INT {
                ci[k].resize(m, 0);
                host_try(|eb| unsafe {
                    sift_rs_granule_point_ints(v, col, rp, mp, ci[k].as_mut_ptr(), np, eb)
                })?;
            } else if kind == SIFT_CELL_F8 {
                cf[k].resize(m, 0.0);
                host_try(|eb| unsafe {
                    sift_rs_granule_point_f8(v, col, rp, mp, cf[k].as_mut_ptr(), np, eb)
                })?;
            } else {
                let z = CStrCell {
                    p: ptr::null(),
                    len: 0,
                    isnull: true,
                    _pad: [0; 3],
                };
                cs[k].resize(m, z);
                host_try(|eb| unsafe {
                    sift_rs_granule_point_strs(v, col, rp, mp, cs[k].as_mut_ptr(), eb)
                })?;
            }
        }
        let mut cells = vec![unsafe { core::mem::zeroed::<CCell>() }; nc];
        let mut key = [0u8; 40];
        for j in 0..m {
            for k in 0..nc {
                if !want.is_null() && !unsafe { *want.add(k) } {
                    cells[k] = unsafe { core::mem::zeroed() };
                    cells[k].isnull = true;
                } else {
                    let kind = (unsafe { *spec.kinds.add(k) }) as u32;
                    let mut c = unsafe { core::mem::zeroed::<CCell>() };
                    c.tag = ct[k][usize::from(rows[j])];
                    c.isnull = if kind == SIFT_CELL_STR {
                        cs[k][j].isnull
                    } else {
                        cn[k][j]
                    };
                    if kind == SIFT_CELL_STR {
                        c.s = cs[k][j].p;
                        c.slen = cs[k][j].len;
                    } else {
                        c.i = if !ci[k].is_empty() { ci[k][j] } else { 0 };
                        c.f = if !cf[k].is_empty() { cf[k][j] } else { 0.0 };
                    }
                    if c.tag != 0 {
                        host_try(|eb| unsafe {
                            sift_rs_granule_exc_payload_in(
                                v,
                                k as c_int,
                                c_int::from(rows[j]),
                                &mut ers[k],
                                &mut c.xplen,
                                &mut c.xp,
                                eb,
                            )
                        })?;
                    }
                    cells[k] = c;
                }
            }
            host_try(|eb| unsafe {
                sift_r3_row_key(
                    spec,
                    cells.as_ptr(),
                    tids[lo + j],
                    true,
                    key.as_mut_ptr(),
                    eb,
                )
            })?;
            unsafe { sift_r3_mcxt_switch(old) };
            host_try(|eb| unsafe {
                sift_r3_rowbuf_add(
                    rb,
                    tids[lo + j],
                    FROZEN_XID,
                    0,
                    0,
                    key.as_ptr(),
                    cells.as_ptr(),
                    ptr::null(),
                    eb,
                )
            })?;
            unsafe { sift_r3_mcxt_switch(tmp) };
        }
        Ok(())
    })();
    for er in &mut ers {
        unsafe { sift_exc_reader_close(er) };
    }
    unsafe {
        sift_r3_mcxt_switch(old);
        stor_mcxt_delete(tmp);
    }
    res
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_proj_load_whole_try(
    gcx: *mut c_void,
    io_ptr: *mut c_void,
    spec_ptr: *const c_void,
    remap: *const c_void,
    want: *const bool,
    keyed: bool,
    key_lo: i64,
    key_hi: i64,
    gn: u16,
    rb_out: *mut *mut c_void,
    r0_out: *mut c_int,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let io = unsafe { &*io_ptr.cast::<R3ProjIo>() };
        let spec = unsafe { &*spec_ptr.cast::<CPartSpec>() };
        let mut r0: c_int = 0;
        let mut r1: c_int = c_int::from(gn);
        if keyed {
            let col = c_int::from(unsafe { *spec.sort_cols });
            let mut len: c_int = 0;
            host_try(|eb| unsafe { sift_rs_granule_chunk_len(&io.view, col, &mut len, eb) })?;
            let sz = len.max(1) as usize;
            let mut iv = vec![0i64; sz];
            let mut nv = vec![false; sz];
            let mut tv = vec![0u8; sz];
            let mut ntags: c_int = 0;
            host_try(|eb| unsafe {
                sift_rs_granule_ints(&io.view, col, iv.as_mut_ptr(), nv.as_mut_ptr(), eb)
            })?;
            host_try(|eb| unsafe {
                sift_rs_granule_tags(&io.view, col, tv.as_mut_ptr(), &mut ntags, eb)
            })?;
            unsafe {
                let _ = sift_rs_proj_window_rows(
                    iv.as_ptr(),
                    nv.as_ptr(),
                    tv.as_ptr(),
                    len,
                    key_lo,
                    key_hi,
                    &mut r0,
                    &mut r1,
                    ptr::null_mut(),
                );
            }
        }
        let rb = unsafe { rowbuf_new_in_cx(gcx, spec)? };
        host_try(|eb| unsafe {
            sift_r3_rowbuf_add_granule_ex(
                rb,
                &io.view,
                ptr::null(),
                spec,
                ptr::null(),
                remap.cast(),
                r0,
                r1,
                want,
                eb,
            )
        })?;
        unsafe {
            *rb_out = rb.cast();
            *r0_out = r0;
            *n_out = (*rb).n;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_proj_load_window_try(
    gcx: *mut c_void,
    io_ptr: *mut c_void,
    spec_ptr: *const c_void,
    remap: *const c_void,
    want: *const bool,
    lo: u16,
    hi: u16,
    gn: u16,
    use_point: bool,
    rb_out: *mut *mut c_void,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let io = unsafe { &*io_ptr.cast::<R3ProjIo>() };
        let spec = unsafe { &*spec_ptr.cast::<CPartSpec>() };
        let rb = unsafe { rowbuf_new_in_cx(gcx, spec)? };
        if use_point {
            unsafe { proj_add_window(&io.view, spec, want, rb, usize::from(lo), usize::from(hi))? };
        } else {
            host_try(|eb| unsafe {
                sift_r3_rowbuf_add_granule_ex(
                    rb,
                    &io.view,
                    ptr::null(),
                    spec,
                    ptr::null(),
                    remap.cast(),
                    0,
                    c_int::from(gn),
                    want,
                    eb,
                )
            })?;
        }
        unsafe {
            *rb_out = rb.cast();
            *n_out = (*rb).n;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_proj_dv_dead(io_ptr: *mut c_void, row: u16, backward: bool) -> bool {
    let io = unsafe { &mut *io_ptr.cast::<R3ProjIo>() };
    let mut dead = false;
    if backward && !io.dgc.gran.is_null() {
        let _ = unsafe { sift_dv_find(io.dgc.gran.cast(), row, &mut dead) };
    } else {
        dead = !unsafe { sift_f2d_dv_cursor_find((&raw mut io.dgc).cast(), c_int::from(row)) }
            .is_null();
    }
    dead
}
