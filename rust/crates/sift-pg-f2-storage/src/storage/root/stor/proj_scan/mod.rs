mod args;
pub(super) use crate::abi::consts::SIFT_PROJ_LAYOUT_MAX;
use crate::c::sift_host_free;
use crate::f2::manifest::fsm::release_guard::sift_rs_uncommitted_guard_track_part;
use crate::f2::manifest::mf::rt_parts::new_gen_inner;
use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc};
use crate::f2::storage::abi::granule::{CExcReader, CGranuleView, CStrCell};
use crate::f2::storage::abi::granule_gp::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, sift_r3_mcxt_current, sift_r3_mcxt_switch,
};
use crate::f2::storage::build::du::{WriteDeletes, res_to_status, reset_mcxt, unit_to_status};
use crate::f2::storage::build::metadata_hooks::{sift_f2d_dv_cursor_find, sift_f2d_dv_cursor_init};
use crate::f2::storage::build::proj::{
    sift_proj_cursor_columns, sift_proj_cursor_remap, sift_rs_proj_cursor_open,
};
use crate::f2::storage::build::proj_scan::{
    SiftRsProjWindowRowsArgs, sift_rs_proj_mark_read_columns, sift_rs_proj_window_rows,
};
use crate::f2::storage::common::{corrupt_err, pg_rs_call_out, scope_alloc};
use crate::f2::storage::granule::codes::sift_rs_granule_point_strs;
use crate::f2::storage::granule::core::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in,
    sift_rs_granule_ints, sift_rs_granule_open_part, sift_rs_granule_point_f8,
    sift_rs_granule_point_ints, sift_rs_granule_tags, sift_rs_granule_tids_head,
};
use crate::f2::storage::granule::part::part_ngranules;
use crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into;
use crate::f2::storage::granule::part::write_stream::{
    sift_r3_part_rows_writer_append, sift_r3_part_rows_writer_finish, sift_r3_part_rows_writer_open,
};
use crate::f2::storage::l0::delvec::dv_exports::{
    sift_dv_find, sift_dv_granule, sift_r3_dv_read_stream,
};
use crate::f2::storage::l0::rowbuf::buf_granule::{
    SiftR3RowbufAddGranuleExArgs, sift_r3_row_key, sift_r3_rowbuf_add_granule_ex,
};
use crate::f2::storage::l0::rowbuf::cluster_run::{
    SiftR3RowbufClusterExArgs, sift_r3_rowbuf_cluster_ex,
};
use crate::f2::storage::l0::rowbuf::{
    CCell, CPartSpec, CRowBuf, SiftR3RowbufAddArgs, sift_r3_rowbuf_add, sift_r3_rowbuf_new_named,
    sift_rowbuf_cell, sift_rowbuf_free, sift_rowbuf_rows,
};
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::meta::key_marks::{SiftKeyMarksC, sift_key_marks_open};
use crate::f2::storage::meta::key_plan_probe::{sift_key_marks_spans, sift_key_span_capacity};
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::part::base::read::{sift_part_section, sift_r3_part_read_section};
use crate::f2::storage::root::stor::hooks::sift_f2d_alloc_huge;
use crate::f2::storage::root::stor::{
    ColumnProjection, PartitionTier, StorageAccess, StorageMetadata, stor_mcxt_alloc_zero,
    stor_mcxt_create, stor_mcxt_delete, stor_rel_info, stor_store_info,
};
use crate::guard::call_host;
use crate::host::{
    CDerivedBase, CDerivedPredicate, CSiftProjPartSpec, CSiftProjSpec, SiftDerivedBuildPrefix,
    SiftDerivedRecord, sift_derived_append, sift_mem_release_os,
};
pub use args::*;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{FROZEN_XID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const SIFT_PROJ_PART_ID: u32 = 1;
const SIFT_PROJ_SEC_KEY_MARKS: u16 = 0x020D;
pub(super) use crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::f2::storage::abi::consts::{
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_MAX_PART_LEVEL, SIFT_TIER_COLD_L2, SIFT_TIER_WARM_L1,
};
#[repr(C)]
#[derive(Debug)]
pub struct SiftProjRead {
    pub rel: *mut HostRel,
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub dir: *mut CGranuleDesc,
    pub dv: *mut c_void,
    pub marks: SiftKeyMarksC,
}
use crate::f2::storage::build::metadata_hooks::CDvCursor;
#[repr(C)]
struct ProjIo {
    view: CGranuleView,
    dgc: CDvCursor,
}
unsafe fn rowbuf_new_in_cx(
    gcx: *mut sift_abi::HostMemCtx,
    spec: *const CPartSpec,
) -> Result<*mut CRowBuf, SiftError> {
    unsafe {
        let old = { sift_r3_mcxt_current() };
        {
            sift_r3_mcxt_switch(gcx)
        };
        let mut rb = ptr::null_mut();
        let r =
            call_host(|eb| sift_r3_rowbuf_new_named(spec, c"sift f2 rowbuf".as_ptr(), &mut rb, eb));
        {
            sift_r3_mcxt_switch(old)
        };
        r?;
        Ok(rb)
    }
}
pub unsafe fn sift_r3_pa_flush_rows_try(
    SiftR3PaFlushRowsTryArgs {
        index,
        layout_ptr,
        source_ptr,
        rows,
        writer_slot,
        part_gen_slot,
        budget,
        new_rows_out,
    }: SiftR3PaFlushRowsTryArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let layout = { &*layout_ptr.cast::<CSiftProjPartSpec>() };
            let spec: *const CPartSpec = (&raw const layout.spec).cast();
            let src_level = { *source_ptr.cast::<u8>().add(8) };
            let tier = if src_level >= SIFT_MAX_PART_LEVEL as u8 {
                SIFT_TIER_COLD_L2
            } else {
                SIFT_TIER_WARM_L1
            };
            let old = { sift_r3_mcxt_current() };
            let write_cx = { stor_mcxt_create(old, c"sift projection write".as_ptr(), 0)? };
            {
                sift_r3_mcxt_switch(write_cx)
            };
            let inner = (|| -> Result<(), SiftError> {
                if (*writer_slot).is_null() {
                    {
                        sift_r3_mcxt_switch(old)
                    };
                    let pgen = new_gen_inner(index, 1)?;
                    {
                        *part_gen_slot = pgen
                    };
                    let mut w = ptr::null_mut();
                    {
                        sift_r3_part_rows_writer_open(
                            index,
                            SIFT_PROJ_PART_ID,
                            pgen,
                            u16::from(src_level),
                            tier,
                            &mut w,
                        )
                    }?;
                    {
                        *writer_slot = w.cast();
                        sift_r3_mcxt_switch(write_cx);
                    }
                }
                {
                    sift_rowbuf_sort(rows.cast(), spec.cast())
                };
                let mut moved = false;
                {
                    sift_r3_rowbuf_cluster_ex(SiftR3RowbufClusterExArgs {
                        rb: rows.cast(),
                        spec,
                        tier,
                        gate: ptr::null_mut(),
                        orig_kinds: ptr::null(),
                        allow_morton: true,
                        cross_out: ptr::null_mut(),
                        moved_out: &mut moved,
                    })
                }?;
                let mut col_in = [0u64; SIFT_PROJ_LAYOUT_MAX * 12];
                let mut r = { sift_rowbuf_rows(rows.cast(), col_in.as_mut_ptr().cast(), spec) };
                r.bulk_tail = true;
                { sift_r3_part_rows_writer_append((*writer_slot).cast(), (&raw const r).cast()) }?;
                Ok(())
            })();
            {
                sift_r3_mcxt_switch(old);
                stor_mcxt_delete(write_cx);
            }
            inner?;
            {
                sift_rowbuf_free(rows.cast())
            };
            let nr = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_rowbuf_new_named(spec, c"sift f2 rowbuf".as_ptr(), output, eb)
            })?;
            *new_rows_out = nr.cast();
            sift_mem_release_os(budget as usize);
            Ok(())
        })()
    }
}
pub unsafe fn sift_r3_pa_write_setup_try(
    SiftR3PaWriteSetupTryArgs {
        heap,
        index,
        base_ptr,
        layout_ptr,
        part_ptr,
        part_id,
        build_ptr,
        cursor_out,
        pred_out,
        source_out,
        want_out,
        ncols_out,
        kinds_out,
        budget_out,
    }: SiftR3PaWriteSetupTryArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let base = { &*base_ptr.cast::<CDerivedBase>() };
            let layout = { &*layout_ptr.cast::<CSiftProjPartSpec>() };
            let s0 = { stor_store_info(base.store.cast(), 0) };
            let s1 = { stor_store_info(base.store.cast(), 1) };
            let base_spec = s1.kinds.cast::<CPartSpec>();
            let src = scope_alloc(size_of::<CPartDesc>(), false)?.cast::<CPartDesc>();
            {
                *src = *part_ptr.cast::<CPartDesc>()
            };
            if (u32::from({ (*src).flags }) & SIFT_PART_FLAG_DV_SETTLED) == 0 {
                {
                    (*src).dv_blk = INVALID_BLOCK_NUMBER;
                    *src.byte_add(64).cast::<u64>() = 0;
                }
            }
            let pred =
                scope_alloc(size_of::<CDerivedPredicate>(), true)?.cast::<CDerivedPredicate>();
            let mut pr = ColumnProjection {
                index: index.cast(),
                predicate: pred.cast(),
                ..ColumnProjection::new(6, 3, heap.cast())
            };
            {
                pr.project_result()?
            };
            let mut remap: *mut c_void = ptr::null_mut();
            if s0.detail != 0 {
                let opart = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_r3_part_open_desc(base.rel, part_ptr.cast(), part_id, output, eb)
                })?;
                let mut rmr = PartitionTier {
                    partition: base.store.cast(),
                    data: opart.cast(),
                    ..PartitionTier::new(2, 0, base.rel.cast())
                };
                {
                    rmr.partition_result()?
                };
                remap = core::ptr::with_exposed_provenance_mut(rmr.value as usize);
            }
            let mut cur = ptr::null_mut();
            {
                sift_rs_proj_cursor_open(
                    base.rel,
                    src.cast(),
                    part_id,
                    base_spec.cast(),
                    false,
                    &mut cur,
                )
            }?;
            let mut want: *mut bool = ptr::null_mut();
            if !remap.is_null() {
                {
                    sift_proj_cursor_remap(cur, remap)
                };
            } else {
                let b_ncols = { (*base_spec).ncols } as usize;
                want = scope_alloc(b_ncols.max(1), true)?.cast::<bool>();
                let mut lay_leaves = [0i16; SIFT_PROJ_LAYOUT_MAX];
                for i in 0..layout.nlay as usize {
                    lay_leaves[i] = layout.lay[i].leaf;
                }
                let indkey = if base.rel == heap {
                    ptr::null()
                } else {
                    {
                        stor_rel_info(base.rel, ptr::null_mut())
                            .descriptor
                            .cast::<i16>()
                    }
                };
                let leaf_attno = s0.parent.cast::<i16>();
                for c in 0..s0.mode as usize {
                    let mut att = i32::from({ *leaf_attno.add(c) });
                    if !indkey.is_null() && att > 0 {
                        att = i32::from({ *indkey.add((att - 1) as usize) });
                    }
                    if att > 0 {
                        let mut br = StorageMetadata {
                            kind: 5,
                            mode: 7,
                            result_code: att - FIRST_LOW_INVALID_HEAP_ATT,
                            relation: ({ (*pred).attrs }).cast(),
                            ..Default::default()
                        };
                        {
                            br.inspect()
                        };
                        if br.mode != 0 {
                            {
                                *want.add(c) = true
                            };
                        }
                    }
                }
                let _ = {
                    sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
                        sift_rs_proj_mark_read_columns(
                            lay_leaves.as_ptr(),
                            layout.nlay,
                            (*base_spec).parent,
                            s0.mode,
                            want,
                        )
                    })
                };
                {
                    sift_proj_cursor_columns(cur, want)
                };
            }
            let bpref = { &*build_ptr.cast::<SiftDerivedBuildPrefix>() };
            *source_out = src.cast();
            *pred_out = pred.cast();
            *cursor_out = cur.cast();
            *want_out = want;
            *ncols_out = layout.spec.ncols;
            *kinds_out = layout.spec.kinds;
            *budget_out = (bpref.budget / 2).max(65_536);
            Ok(())
        })()
    }
}
pub unsafe fn sift_r3_pa_eval_row_try(
    SiftR3PaEvalRowTryArgs {
        pred,
        base,
        spec_ptr,
        layout_ptr,
        build_ptr,
        rb_ptr,
        row,
        pass_out,
        where_exc_out,
        tid_out,
        key_out,
        cells_out,
    }: SiftR3PaEvalRowTryArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            {
                *where_exc_out = false;
                (*build_ptr.cast::<SiftDerivedBuildPrefix>()).base_rows_rescanned += 1;
            }
            let mut pr = sift_pg_base::req!(ColumnProjection; kind: 6, mode: 4);
            pr.count = row;
            pr.relation = pred.cast();
            pr.index = base.cast_mut().cast();
            pr.predicate = rb_ptr.cast_mut();
            {
                pr.project_result()?
            };
            let pass = pr.result_code != 0;
            *pass_out = pass;
            if !pass {
                *where_exc_out = pr.detail != 0;
            } else {
                let (layout, spec, rb) = {
                    (
                        &*layout_ptr.cast::<CSiftProjPartSpec>(),
                        &*spec_ptr.cast::<CSiftProjSpec>(),
                        &*rb_ptr.cast::<CRowBuf>(),
                    )
                };
                for i in 0..layout.nlay as usize {
                    {
                        *cells_out.add(i) =
                            sift_rowbuf_cell(rb, i32::from(layout.lay[i].leaf), row);
                    }
                }
                let mut exc = false;
                for k in 0..spec.nkeys as usize {
                    exc |= { (*cells_out.add(k)).tag } != 0;
                }
                let tid = { *rb.tid.add(row as usize) };
                *where_exc_out = exc;
                *tid_out = tid;
                call_host(|eb| {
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
        })()
    }
}
pub unsafe fn sift_r3_pa_write_finish_try(
    SiftR3PaWriteFinishTryArgs {
        build_ptr,
        part_ptr,
        source_ptr,
        part_writer,
        part_gen,
        part_id,
        where_exc,
        pred,
        want,
    }: SiftR3PaWriteFinishTryArgs,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let src = { &*source_ptr.cast::<CPartDesc>() };
            let part = { &*part_ptr.cast::<CPartDesc>() };
            let src_ndead = { *source_ptr.byte_add(64).cast::<u64>() } as u32;
            let mut rec = { core::mem::zeroed::<SiftDerivedRecord>() };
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
                let mut pd = { core::mem::zeroed::<CPartDesc>() };
                { sift_r3_part_rows_writer_finish(part_writer.cast(), &mut pd) }?;
                {
                    ptr::copy_nonoverlapping(
                        (&raw const pd).cast::<u8>(),
                        (&raw mut rec.part).cast::<u8>(),
                        312,
                    )
                };
                let guard = {
                    build_ptr
                        .byte_add(size_of::<SiftDerivedBuildPrefix>())
                        .cast()
                };
                call_host(|eb| {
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
            {
                sift_derived_append(build_ptr, &rec)
            };
            let mut er = ColumnProjection::new(6, 5, pred.cast());
            {
                er.project_result()?
            };
            {
                sift_host_free(pred);
                sift_host_free(source_ptr.cast_mut());
                if !want.is_null() {
                    sift_host_free(want);
                }
            }
            Ok(())
        })()
    }
}
/* ---- `proj_ffi/mod.rs` scan hooks + `sift_proj_read_open` ---- */
unsafe fn proj_read_open_inner(
    rel: *mut HostRel,
    d: *const CPartDesc,
    part_id: u32,
) -> Result<*mut SiftProjRead, SiftError> {
    unsafe {
        let read = scope_alloc(size_of::<SiftProjRead>(), true)?.cast::<SiftProjRead>();
        let part = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_part_open_desc(rel, d, part_id, output, eb)
        })?;
        let dir = { WriteDeletes::granule_directory(rel, part.cast()) }?;
        let mut dv: *mut c_void = ptr::null_mut();
        if { (*d).dv_blk } != INVALID_BLOCK_NUMBER {
            let ng = part_ngranules(part);
            let mut grows = vec![0u16; ng.max(1) as usize];
            for g in 0..ng as usize {
                grows[g] = (*dir.add(g)).nrows;
            }
            let mut dv_typed = ptr::null_mut();
            let _: u32 = sift_pg_base::guard::result_out(0, |output| {
                sift_r3_dv_read_stream(rel, d, grows.as_ptr(), output, &mut dv_typed)
            })?;
            dv = dv_typed.cast();
        }
        {
            (*read).rel = rel;
            (*read).part = part;
            (*read).dir = dir;
            (*read).dv = dv;
        }
        Ok(read)
    }
}
pub unsafe extern "C" fn sift_proj_read_open(
    rel: *mut HostRel,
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
pub unsafe fn sift_r3_proj_cursor_init_pg_try(
    SiftR3ProjCursorInitPgTryArgs {
        rel,
        d,
        part_id,
        read_in,
        read_out,
        owned_out,
        gcx_out,
        io_out,
        ng_out,
    }: SiftR3ProjCursorInitPgTryArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let cur = { sift_r3_mcxt_current() };
            if read_in.is_null() {
                let cx = { stor_mcxt_create(cur, c"sift proj part".as_ptr(), 0)? };
                {
                    sift_r3_mcxt_switch(cx)
                };
                let r = (|| -> Result<(), SiftError> {
                    let rd = { proj_read_open_inner(rel, d.cast(), part_id)? };
                    let gcx = { stor_mcxt_create(cx, c"sift proj granule".as_ptr(), 0)? };
                    let io = { stor_mcxt_alloc_zero(cx, size_of::<ProjIo>())? };
                    *read_out = rd.cast();
                    *gcx_out = gcx;
                    *io_out = io;
                    *owned_out = cx;
                    Ok(())
                })();
                {
                    sift_r3_mcxt_switch(cur)
                };
                r?;
            } else {
                let gcx = { stor_mcxt_create(cur, c"sift proj granule".as_ptr(), 0)? };
                let io = scope_alloc(size_of::<ProjIo>(), true)?;
                *read_out = read_in;
                *owned_out = ptr::null_mut();
                *gcx_out = gcx;
                *io_out = io;
            }
            let rd = { &*(*read_out).cast::<SiftProjRead>() };
            *ng_out = part_ngranules(rd.part);
            Ok(())
        })()
    }
}
pub unsafe fn sift_r3_proj_seek_try(
    SiftR3ProjSeekTryArgs {
        read_ptr,
        ks,
        plan,
        spans_out,
        nspans_out,
        ng_out,
        found_out,
        err,
    }: SiftR3ProjSeekTryArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let read = { &mut *read_ptr.cast::<SiftProjRead>() };
        let ng = part_ngranules(read.part);
        *found_out = false;
        *spans_out = ptr::null_mut();
        *nspans_out = 0;
        *ng_out = ng;
        let res = (|| -> Result<(), SiftError> {
            if { sift_part_section(read.part, SIFT_PROJ_SEC_KEY_MARKS) }.is_null() {
                return Ok(());
            }
            let cap = { sift_key_span_capacity(plan.cast(), ng) };
            if read.marks.base.is_null() {
                let mut cr = StorageAccess::new(2, 4, read_ptr.cast());
                {
                    cr.access_result()?
                };
                let old = { sift_r3_mcxt_current() };
                {
                    sift_r3_mcxt_switch(cr.result.cast())
                };
                let mut len: u64 = 0;
                let mut blob = ptr::null_mut();
                let sres = call_host(|eb| {
                    sift_r3_part_read_section(
                        read.rel,
                        read.part,
                        SIFT_PROJ_SEC_KEY_MARKS,
                        &mut len,
                        &mut blob,
                        eb,
                    )
                });
                {
                    sift_r3_mcxt_switch(old)
                };
                sres?;
                let merr =
                    { sift_key_marks_open(blob.cast(), len, ks.cast(), ng, &mut read.marks) };
                if !merr.is_null() {
                    let s = { CStr::from_ptr(merr) }.to_string_lossy();
                    return Err(corrupt_err(format!("{s}.")));
                }
            }
            let sp = scope_alloc((cap.max(1) as usize) * size_of::<[u32; 2]>(), false)?
                .cast::<[u32; 2]>();
            let ns = { sift_key_marks_spans(&read.marks, plan.cast(), sp) };
            *spans_out = sp;
            *nspans_out = ns;
            *found_out = true;
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_proj_open_granule_try(
    read_ptr: *mut c_void,
    gcx: *mut sift_abi::HostMemCtx,
    io_ptr: *mut c_void,
    want: *const bool,
    g: u32,
    gn_out: &mut u16,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let read = { &*read_ptr.cast::<SiftProjRead>() };
            let io = { &mut *io_ptr.cast::<ProjIo>() };
            let gd = { &*read.dir.add(g as usize) };
            {
                reset_mcxt(gcx)
            };
            let old = { sift_r3_mcxt_current() };
            {
                sift_r3_mcxt_switch(gcx)
            };
            let r = (|| -> Result<(), SiftError> {
                let mut eb = SiftErrBuf::default();
                let rec = { sift_f2d_alloc_huge(gcx, gd.data_len as usize, false, &mut eb) };
                if rec.is_null() {
                    return Err(crate::f2::storage::common::err_from_buf(
                        SiftStatus::ErrOom,
                        &eb,
                    ));
                }
                { sift_r3_part_read_granule_into(read.rel, read.part, g, want, gd, rec.cast()) }?;
                {
                    sift_rs_granule_open_part(
                        read.rel,
                        read.part,
                        rec.cast(),
                        gd.data_len,
                        gd,
                        &mut io.view,
                    )
                }?;
                Ok(())
            })();
            {
                sift_r3_mcxt_switch(old)
            };
            r?;
            let dvg: *const crate::f2::storage::l0::delvec::CDvGran = if read.dv.is_null() {
                ptr::null()
            } else {
                sift_dv_granule(read.dv.cast(), g)
            };
            {
                sift_f2d_dv_cursor_init((&raw mut io.dgc).cast(), dvg);
                *gn_out = gd.nrows;
            }
            Ok(())
        })()
    }
}
unsafe fn proj_add_window(
    v: &CGranuleView,
    spec: &CPartSpec,
    want: *const bool,
    rb: *mut CRowBuf,
    lo: usize,
    hi: usize,
) -> Result<(), SiftError> {
    unsafe {
        let old = { sift_r3_mcxt_current() };
        let tmp = { stor_mcxt_create(old, c"sift proj window".as_ptr(), 0)? };
        {
            sift_r3_mcxt_switch(tmp)
        };
        let nc = spec.ncols as usize;
        let mut ers = vec![{ core::mem::zeroed::<CExcReader>() }; nc];
        let res = (|| -> Result<(), SiftError> {
            let m = hi - lo;
            let rows: Vec<u16> = (lo..hi).map(|x| x as u16).collect();
            let mut tids = vec![0u64; hi];
            { sift_rs_granule_tids_head(v, hi as c_int, tids.as_mut_ptr()) }?;
            let nrows_g = usize::from({ (*v.hdr).nrows });
            let mut ci: Vec<Vec<i64>> = vec![Vec::new(); nc];
            let mut cf: Vec<Vec<f64>> = vec![Vec::new(); nc];
            let mut cs: Vec<Vec<CStrCell>> = vec![Vec::new(); nc];
            let mut cn: Vec<Vec<bool>> = vec![Vec::new(); nc];
            let mut ct: Vec<Vec<u8>> = vec![Vec::new(); nc];
            for k in 0..nc {
                if !want.is_null() && !{ *want.add(k) } {
                    continue;
                }
                cn[k] = vec![false; m];
                ct[k] = vec![0u8; nrows_g];
                let mut ntags: c_int = 0;
                { sift_rs_granule_tags(v, k as c_int, ct[k].as_mut_ptr(), &mut ntags) }?;
                let kind = ({ *spec.kinds.add(k) }) as u32;
                let (col, rp, mp, np) = (k as c_int, rows.as_ptr(), m as u16, cn[k].as_mut_ptr());
                if kind == SIFT_CELL_INT {
                    ci[k].resize(m, 0);
                    { sift_rs_granule_point_ints(v, col, rp, mp, ci[k].as_mut_ptr(), np) }?;
                } else if kind == SIFT_CELL_F8 {
                    cf[k].resize(m, 0.0);
                    { sift_rs_granule_point_f8(v, col, rp, mp, cf[k].as_mut_ptr(), np) }?;
                } else {
                    let z = CStrCell {
                        p: ptr::null(),
                        len: 0,
                        isnull: true,
                    };
                    cs[k].resize(m, z);
                    { sift_rs_granule_point_strs(v, col, rp, mp, cs[k].as_mut_ptr()) }?;
                }
            }
            let mut cells = vec![{ core::mem::zeroed::<CCell>() }; nc];
            let mut key = [0u8; 40];
            for j in 0..m {
                for k in 0..nc {
                    if !want.is_null() && !{ *want.add(k) } {
                        cells[k] = core::mem::zeroed();
                        cells[k].isnull = true;
                    } else {
                        let kind = ({ *spec.kinds.add(k) }) as u32;
                        let mut c = { core::mem::zeroed::<CCell>() };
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
                            {
                                sift_rs_granule_exc_payload_in(
                                    v,
                                    k as c_int,
                                    c_int::from(rows[j]),
                                    &mut ers[k],
                                    &mut c.xplen,
                                    &mut c.xp,
                                )
                            }?;
                        }
                        cells[k] = c;
                    }
                }
                call_host(|eb| {
                    sift_r3_row_key(
                        spec,
                        cells.as_ptr(),
                        tids[lo + j],
                        true,
                        key.as_mut_ptr(),
                        eb,
                    )
                })?;
                {
                    sift_r3_mcxt_switch(old)
                };
                {
                    sift_r3_rowbuf_add(SiftR3RowbufAddArgs {
                        rb,
                        tid: tids[lo + j],
                        xmin: FROZEN_XID,
                        cmin: 0,
                        subxid: 0,
                        key: key.as_ptr(),
                        cells: cells.as_ptr(),
                        elem: ptr::null(),
                    })
                }?;
                {
                    sift_r3_mcxt_switch(tmp)
                };
            }
            Ok(())
        })();
        for er in &mut ers {
            {
                sift_exc_reader_close(er)
            };
        }
        {
            sift_r3_mcxt_switch(old);
            stor_mcxt_delete(tmp);
        }
        res
    }
}
pub unsafe fn sift_r3_proj_load_whole_try(
    SiftR3ProjLoadWholeTryArgs {
        gcx,
        io_ptr,
        spec_ptr,
        remap,
        want,
        keyed,
        key_lo,
        key_hi,
        gn,
        rb_out,
        r0_out,
        n_out,
    }: SiftR3ProjLoadWholeTryArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let (io, spec) = { (&*io_ptr.cast::<ProjIo>(), &*spec_ptr.cast::<CPartSpec>()) };
            let mut r0: c_int = 0;
            let mut r1: c_int = c_int::from(gn);
            if keyed {
                let col = c_int::from({ *spec.sort_cols });
                let mut len: c_int = 0;
                { sift_rs_granule_chunk_len(&io.view, col, &mut len) }?;
                let sz = len.max(1) as usize;
                let mut iv = vec![0i64; sz];
                let mut nv = vec![false; sz];
                let mut tv = vec![0u8; sz];
                let mut ntags: c_int = 0;
                { sift_rs_granule_ints(&io.view, col, iv.as_mut_ptr(), nv.as_mut_ptr()) }?;
                { sift_rs_granule_tags(&io.view, col, tv.as_mut_ptr(), &mut ntags) }?;
                {
                    let _ = sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
                        sift_rs_proj_window_rows(SiftRsProjWindowRowsArgs {
                            iv: iv.as_ptr(),
                            nv: nv.as_ptr(),
                            tv: tv.as_ptr(),
                            len,
                            key_lo,
                            key_hi,
                            r0_out: &mut r0,
                            r1_out: &mut r1,
                        })
                    });
                }
            }
            let rb = { rowbuf_new_in_cx(gcx, spec)? };
            {
                sift_r3_rowbuf_add_granule_ex(SiftR3RowbufAddGranuleExArgs {
                    rb,
                    v: &io.view,
                    vers: ptr::null(),
                    spec,
                    code_map: ptr::null(),
                    remap: remap.cast(),
                    r0,
                    r1,
                    want,
                })
            }?;
            {
                *rb_out = rb.cast();
                *r0_out = r0;
                *n_out = (*rb).n;
            }
            Ok(())
        })()
    }
}
pub unsafe fn sift_r3_proj_load_window_try(
    SiftR3ProjLoadWindowTryArgs {
        gcx,
        io_ptr,
        spec_ptr,
        remap,
        want,
        lo,
        hi,
        gn,
        use_point,
        rb_out,
        n_out,
        err,
    }: SiftR3ProjLoadWindowTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (io, spec) = { (&*io_ptr.cast::<ProjIo>(), &*spec_ptr.cast::<CPartSpec>()) };
            let rb = { rowbuf_new_in_cx(gcx, spec)? };
            if use_point {
                {
                    proj_add_window(&io.view, spec, want, rb, usize::from(lo), usize::from(hi))?
                };
            } else {
                {
                    sift_r3_rowbuf_add_granule_ex(SiftR3RowbufAddGranuleExArgs {
                        rb,
                        v: &io.view,
                        vers: ptr::null(),
                        spec,
                        code_map: ptr::null(),
                        remap: remap.cast(),
                        r0: 0,
                        r1: c_int::from(gn),
                        want,
                    })
                }?;
            }
            {
                *rb_out = rb.cast();
                *n_out = (*rb).n;
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_proj_dv_dead(io_ptr: *mut c_void, row: u16, backward: bool) -> bool {
    unsafe {
        let io = { &mut *io_ptr.cast::<ProjIo>() };
        let mut dead = false;
        if backward && !io.dgc.gran.is_null() {
            let _ = { sift_dv_find(io.dgc.gran, row, &mut dead) };
        } else {
            dead =
                !{ sift_f2d_dv_cursor_find((&raw mut io.dgc).cast(), c_int::from(row)) }.is_null();
        }
        dead
    }
}
