pub(super) use crate::abi::consts::SIFT_PROJ_LAYOUT_MAX;
use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::c::sift_host_free;
use crate::f2::manifest::mf::rt_parts::new_gen_inner;
use crate::f2::storage::abi::base::{CColIn, CGranuleDesc, CPartDesc};
use crate::f2::storage::abi::granule::{CExcReader, CGranuleView, CStrCell};
use crate::f2::storage::abi::granule_gp::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, sift_r3_mcxt_current};
use crate::f2::storage::build::du::{WriteDeletes, res_to_status, reset_mcxt};
use crate::f2::storage::build::metadata_hooks::{sift_f2d_dv_cursor_find, sift_f2d_dv_cursor_init};
use crate::f2::storage::build::proj::{sift_proj_cursor_columns, sift_proj_cursor_remap, sift_rs_proj_cursor_open};
use crate::f2::storage::build::proj_scan::sift_rs_proj_mark_read_columns;
use crate::f2::storage::common::{corrupt_err, pg_rs_call_out, scope_alloc};
use crate::f2::storage::granule::codes::sift_rs_granule_point_strs;
use crate::f2::storage::granule::core::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in, sift_rs_granule_ints,
    sift_rs_granule_open_part, sift_rs_granule_point_f8, sift_rs_granule_point_ints, sift_rs_granule_tags,
    sift_rs_granule_tids_head,
};
use crate::f2::storage::granule::part::part_ngranules;
use crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_into;
use crate::f2::storage::granule::part::write_stream::{
    PartRowsWriter, part_rows_writer_append_impl, part_rows_writer_finish_impl, part_rows_writer_open_impl,
};
use crate::f2::storage::l0::delvec::dv_exports::{sift_dv_find, sift_dv_granule, sift_r3_dv_read_stream};
use crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_add_granule_ex;
use crate::f2::storage::l0::rowbuf::cluster_run::sift_r3_rowbuf_cluster_ex;
use crate::f2::storage::l0::rowbuf::{CRowBuf, RowBufGuard, sift_r3_rowbuf_add, sift_rowbuf_cell, sift_rowbuf_rows};
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use crate::f2::storage::meta::key_plan_probe::{sift_key_marks_spans, sift_key_span_capacity};
use crate::f2::storage::part::base::api::{sift_part_section, sift_r3_part_read_section};
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::root::stor::hooks::sift_f2d_alloc_huge;
use crate::f2::storage::root::stor::{
    ColumnProjection, PartitionTier, StorageAccess, StorageMetadata, stor_mcxt_create,
};
use crate::host::{
    CDerivedBase, CDerivedPredicate, CSiftProjPartSpec, CSiftProjSpec, SiftDerivedBuild, SiftDerivedRecord,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{FROZEN_XID, INVALID_BLOCK_NUMBER};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
const SIFT_PROJ_PART_ID: u32 = 1;
const SIFT_PROJ_SEC_KEY_MARKS: u16 = 0x020D;
pub(super) use crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::f2::storage::abi::consts::{
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_MAX_PART_LEVEL, SIFT_TIER_COLD_L2, SIFT_TIER_WARM_L1,
};
#[repr(C)]
#[derive(Debug)]
pub(crate) struct SiftProjRead {
    rel: *mut HostRel,
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub dir: *mut CGranuleDesc,
    pub dv: *mut c_void,
    pub marks: HeldKeyMarks,
}
use crate::f2::storage::build::metadata_hooks::CDvCursor;
#[derive(Debug)]
pub(crate) struct ProjIo {
    view: CGranuleView,
    dgc: CDvCursor,
    rec: *mut u8,
}
impl ProjIo {
    pub(crate) fn new() -> Self {
        Self {
            view: sift_pg_base::zero::FromZeros::new_zeroed(),
            dgc: CDvCursor { gran: ptr::null(), pos: 0 },
            rec: ptr::null_mut(),
        }
    }
}
unsafe fn rowbuf_new_in_cx(gcx: &sift_abi::HostMemCtx, spec: &CSiftPartSpec) -> Result<RowBufGuard, SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx.as_ptr());
        RowBufGuard::new(spec, c"sift f2 rowbuf")
    }
}
use crate::storage::abi::structs::{CSiftColRemap, CSiftPartDesc};
use crate::storage::build::proj::ProjCursor;
use crate::storage::granule::part::write_stream::CPartRowsWriter;
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
pub(crate) struct ProjectionWrite {
    source: CSiftPartDesc,
    pred: CDerivedPredicate,
    pub(crate) cursor: *mut ProjCursor,
    _columns: Vec<bool>,
    writer: *mut CPartRowsWriter,
    generation: u64,
    where_exc: bool,
}
impl Drop for ProjectionWrite {
    fn drop(&mut self) {
        self.close_cursor();
    }
}
impl ProjectionWrite {
    pub(crate) fn close_cursor(&mut self) {
        let cursor = core::mem::replace(&mut self.cursor, ptr::null_mut());
        unsafe { crate::storage::build::proj::sift_proj_cursor_close(cursor) };
    }

    pub(crate) unsafe fn flush(
        &mut self,
        index: &HostRel,
        spec: &CSiftPartSpec,
        rows: &mut CRowBuf,
    ) -> Result<(), SiftError> {
        unsafe {
            let src_level = self.source.level;
            let tier = if src_level >= SIFT_MAX_PART_LEVEL as u8 { SIFT_TIER_COLD_L2 } else { SIFT_TIER_WARM_L1 };
            let old = sift_r3_mcxt_current();
            let write_cx = stor_mcxt_create(old.as_ref(), c"sift projection write", 0)?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(write_cx.mcxt().as_ptr());
            if self.writer.is_null() {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(old);
                let pgen = new_gen_inner(index, 1)?;
                self.generation = pgen;
                self.writer =
                    part_rows_writer_open_impl(index, SIFT_PROJ_PART_ID, pgen, u16::from(src_level), tier)?.into_raw();
            }
            sift_rowbuf_sort(rows, spec);
            let mut moved = false;
            { sift_r3_rowbuf_cluster_ex(rows, spec, tier, None, ptr::null(), true, None, &mut moved) }?;
            let mut col_in = vec![CColIn::default(); spec.ncols.max(0) as usize];
            let mut r = sift_rowbuf_rows(rows, &mut col_in, spec)?;
            r.bulk_tail = true;
            part_rows_writer_append_impl(&mut *self.writer, &*(&raw const r).cast())?;
            Ok(())
        }
    }
    pub(crate) unsafe fn open(
        heap: &HostRel,
        index: &HostRel,
        base: &CDerivedBase,
        layout: &CSiftProjPartSpec,
        part: &CSiftPartDesc,
        part_id: u32,
    ) -> Result<Self, SiftError> {
        unsafe {
            let s0 = &*base.store.cast::<sift_pg_table::types::CSiftF2Store>();
            let base_spec = &raw const s0.spec;
            let mut src = *part;
            if (u32::from(src.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0 {
                src.dv_blk = INVALID_BLOCK_NUMBER;
                src.ndead = 0;
            }
            let mut pred = CDerivedPredicate::default();
            let mut pr = ColumnProjection {
                index: index.as_ptr().cast(),
                predicate: (&raw mut pred).cast(),
                ..ColumnProjection::new(6, 3, heap)
            };
            pr.project_result()?;
            let mut remap: *mut c_void = ptr::null_mut();
            if !s0.host.is_null() && (*s0.host).build_col_remap.is_some() {
                let opart = sift_r3_part_open_desc(&*base.rel, &*ptr::from_ref(part).cast(), part_id)?.into_raw();
                let mut rmr = PartitionTier {
                    partition: base.store.cast(),
                    data: opart.cast(),
                    ..PartitionTier::new(2, 0, base.rel)
                };
                rmr.partition_result()?;
                remap = core::ptr::with_exposed_provenance_mut(rmr.value as usize);
            }
            let mut want = Vec::new();
            if remap.is_null() {
                want.resize(s0.ncols as usize, false);
                let mut lay_leaves = [0i16; SIFT_PROJ_LAYOUT_MAX];
                for i in 0..layout.nlay as usize {
                    lay_leaves[i] = layout.lay[i].leaf;
                }
                let leaf_attno = s0.leaf_attno;
                for c in 0..s0.ncols as usize {
                    let mut att = i32::from(*leaf_attno.add(c));
                    if att > 0 {
                        att = (*base.rel).index_attno(att as usize - 1).map_or(att, i32::from);
                    }
                    if att > 0 {
                        let mut br = StorageMetadata {
                            kind: 5,
                            mode: 7,
                            result_code: att - FIRST_LOW_INVALID_HEAP_ATT,
                            relation: pred.attrs.cast(),
                            ..Default::default()
                        };
                        br.inspect();
                        if br.mode != 0 {
                            want[c] = true;
                        }
                    }
                }
                sift_rs_proj_mark_read_columns(
                    lay_leaves.as_ptr(),
                    layout.nlay,
                    (*base_spec).parent,
                    s0.ncols,
                    want.as_mut_ptr(),
                )?;
            }
            let mut cur = ptr::null_mut();
            sift_rs_proj_cursor_open(
                sift_pg_base::pg::held(base.rel),
                (&raw const src).cast(),
                part_id,
                base_spec.cast(),
                false,
                &mut cur,
            )?;
            if remap.is_null() {
                sift_proj_cursor_columns(cur, want.as_ptr());
            } else {
                sift_proj_cursor_remap(cur, remap);
            }
            Ok(Self {
                source: src,
                pred,
                cursor: cur,
                _columns: want,
                writer: ptr::null_mut(),
                generation: 0,
                where_exc: false,
            })
        }
    }
    pub(crate) unsafe fn eval(
        &mut self,
        base: &CDerivedBase,
        spec: &CSiftProjSpec,
        layout: &CSiftProjPartSpec,
        build: &mut SiftDerivedBuild<'_>,
        rb: &CRowBuf,
        row: c_int,
        cells: &mut [CSiftCell],
    ) -> Result<Option<(u64, [u8; SIFT_BOUND_BYTES])>, SiftError> {
        unsafe {
            build.base_rows_rescanned += 1;
            let mut pr = ColumnProjection {
                count: row,
                index: crate::host::input_ptr(base),
                predicate: crate::host::input_ptr(rb),
                ..ColumnProjection::new(6, 4, &raw mut self.pred)
            };
            pr.project_result()?;
            if pr.result_code == 0 {
                self.where_exc |= pr.detail != 0;
                return Ok(None);
            }
            for (cell, col) in cells[..layout.nlay as usize].iter_mut().zip(&layout.lay) {
                *cell = sift_rowbuf_cell(rb, i32::from(col.leaf), row);
            }
            self.where_exc |= cells[..spec.nkeys as usize].iter().any(|cell| cell.tag != 0);
            let tid = *rb.tid.add(row as usize);
            Ok(Some((tid, crate::storage::l0::rowbuf::buf::pack_row_key(&layout.spec, cells, Some(tid))?)))
        }
    }
    pub(crate) unsafe fn finish(mut self, build: &mut SiftDerivedBuild<'_>) -> Result<(), SiftError> {
        unsafe {
            let src = &self.source;
            let mut rec = <SiftDerivedRecord as sift_pg_base::zero::FromZeros>::new_zeroed();
            rec.link.src_gen = src.part_gen;
            rec.link.src_dv_gen = if src.dv_blk != INVALID_BLOCK_NUMBER { src.dv_gen } else { 0 };
            rec.link.src_ndead = src.ndead as u32;
            rec.link.flags = if self.where_exc { SIFT_DERIVED_HAS_WHERE_EXC } else { 0 };
            if !self.writer.is_null() {
                rec.link.derived_gen = self.generation;
                let writer = PartRowsWriter::resume(
                    sift_pg_base::pg::PgBox::from_raw(self.writer)
                        .ok_or_else(|| SiftError::invariant("missing writer"))?,
                )?;
                let pd = part_rows_writer_finish_impl(writer)?;
                rec.part = (&raw const pd).cast::<crate::storage::abi::SiftPartDesc>().read();
                build.guard.track_part(&rec.part, SIFT_PROJ_PART_ID)?;
            }
            build.append(&rec, false)?;
            ColumnProjection::new(6, 5, &raw mut self.pred).project_result()
        }
    }
}
/* ---- `proj_ffi/mod.rs` scan hooks + `sift_proj_read_open` ---- */
fn proj_read_rel(read: &SiftProjRead) -> Result<&HostRel, SiftError> {
    unsafe { read.rel.as_ref() }.ok_or_else(|| SiftError::invariant("the projection reader has no relation"))
}
unsafe fn proj_read_open_inner(rel: &HostRel, d: &CPartDesc, part_id: u32) -> Result<*mut SiftProjRead, SiftError> {
    unsafe {
        let read = scope_alloc(size_of::<SiftProjRead>(), true)?.cast::<SiftProjRead>();
        let part = sift_r3_part_open_desc(rel, &*d, part_id)?.into_raw();
        let dir = { WriteDeletes::granule_directory(rel, part.cast()) }?;
        let mut dv: *mut c_void = ptr::null_mut();
        if { d.dv_blk } != INVALID_BLOCK_NUMBER {
            let ng = part_ngranules(&*part);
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
        read.write(SiftProjRead {
            rel: ptr::from_ref(rel).cast_mut(),
            part,
            dir,
            dv,
            marks: sift_pg_base::zero::FromZeros::new_zeroed(),
        });
        Ok(read)
    }
}
pub unsafe extern "C" fn sift_proj_read_open(
    rel: *mut HostRel,
    d: *const CPartDesc,
    part_id: u32,
) -> *mut sift_abi::handles::SiftProjRead {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(proj_read_open_inner(&*rel, &*d, part_id), eb);
            if let Some(p) = v {
                *out = p.cast();
            }
            st
        })
    }
}
pub(crate) enum ProjSource<'a> {
    Reader(ptr::NonNull<sift_abi::handles::SiftProjRead>),
    Part(&'a HostRel, &'a CPartDesc, u32),
}
pub(crate) unsafe fn open_proj_cursor<'a>(
    source: ProjSource<'_>,
    parent: &'a sift_abi::HostMemCtx,
) -> Result<(*mut c_void, Option<sift_pg_base::pg::PgMemCtx<'a>>, u32), SiftError> {
    unsafe {
        let (read, owner) = match source {
            ProjSource::Part(rel, d, part_id) => {
                let cx = stor_mcxt_create(Some(parent), c"sift proj part", 0)?;
                let guard = sift_pg_base::pg::PgMcxtGuard::switch(cx.mcxt().as_ptr());
                let rd = proj_read_open_inner(rel, d, part_id)?;
                drop(guard);
                (rd, Some(cx))
            }
            ProjSource::Reader(read) => (read.as_ptr().cast(), None),
        };
        let ng = part_ngranules(&*(*read).part);
        Ok((read.cast(), owner, ng))
    }
}
pub(crate) unsafe fn sift_r3_proj_seek_try(
    read: &mut SiftProjRead,
    ks: &sift_f2_wire::key_marks::enc::SiftKeySpec,
    plan: Option<&crate::storage::meta::key_plan::SiftKeyPlanC>,
) -> Result<Option<(Vec<[u32; 2]>, u32)>, SiftError> {
    unsafe {
        let ng = part_ngranules(&*read.part);
        if sift_part_section(read.part, SIFT_PROJ_SEC_KEY_MARKS).is_null() {
            return Ok(None);
        }
        let cap = sift_key_span_capacity(plan, ng);
        if read.marks.get().is_none() {
            let mut cr = StorageAccess::new(2, 4, read);
            cr.access_result()?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cr.result.cast());
            let blob = sift_r3_part_read_section(
                sift_pg_col::host::types::PartReader::borrow(proj_read_rel(read)?, read.part)?,
                SIFT_PROJ_SEC_KEY_MARKS,
            )?
            .map(|bytes| bytes.leak());
            drop(_mcxt);
            let (blob_ptr, len) = blob.map_or((ptr::null(), 0), |b| (b.as_ptr().cast(), b.len() as u64));
            read.marks = HeldKeyMarks::open(blob_ptr, len, ks, ng)
                .map_err(|error| corrupt_err(format!("{}.", error.damage_text())))?;
        }
        let mut spans = vec![[0u32; 2]; cap as usize];
        let ns = read.marks.get().map_or(0, |marks| {
            sift_key_marks_spans(
                &marks,
                plan,
                sift_pg_base::guard::opt_slice_mut(spans.as_mut_ptr().cast(), spans.len()),
            )
        });
        spans.truncate(ns as usize);
        Ok(Some((spans, ng)))
    }
}
pub(crate) unsafe fn sift_r3_proj_open_granule_try(
    read: &SiftProjRead,
    gcx: &sift_abi::HostMemCtx,
    io: &mut ProjIo,
    want: Option<&[bool]>,
    g: u32,
) -> Result<u16, SiftError> {
    unsafe {
        let gd = &*read.dir.add(g as usize);
        reset_mcxt(gcx.as_ptr());
        io.rec = ptr::null_mut();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx.as_ptr());
        let r = (|| -> Result<(), SiftError> {
            let rec = sift_f2d_alloc_huge(Some(gcx), gd.data_len as usize, false)?;
            io.rec = rec.cast();
            let reader = sift_pg_col::host::types::PartReader::borrow(proj_read_rel(read)?, read.part)?;
            let rec_slice = sift_pg_base::guard::opt_slice_mut(rec.cast(), gd.data_len as usize);
            sift_r3_part_read_granule_into(reader, g, want, gd, rec_slice)?;
            io.view = sift_rs_granule_open_part(reader, rec_slice, Some(gd))?;
            Ok(())
        })();
        drop(_mcxt);
        r?;
        let dvg: *const crate::f2::storage::l0::delvec::CDvGran =
            if read.dv.is_null() { ptr::null() } else { sift_dv_granule(read.dv.cast(), g) };
        {
            sift_f2d_dv_cursor_init((&raw mut io.dgc).cast(), dvg);
        }
        Ok(gd.nrows)
    }
}
unsafe fn proj_add_window(
    v: &CGranuleView,
    spec: &CSiftPartSpec,
    want: Option<&[bool]>,
    rb: &mut CRowBuf,
    lo: usize,
    hi: usize,
) -> Result<(), SiftError> {
    unsafe {
        let old = sift_r3_mcxt_current();
        let tmp = stor_mcxt_create(old.as_ref(), c"sift proj window", 0)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp.mcxt().as_ptr());
        let nc = spec.ncols as usize;
        let mut ers = vec![<CExcReader as sift_pg_base::zero::FromZeros>::new_zeroed(); nc];
        let res = (|| -> Result<(), SiftError> {
            let m = hi - lo;
            let rows: Vec<u16> = (lo..hi).map(|x| x as u16).collect();
            let mut tids = vec![0u64; hi];
            { sift_rs_granule_tids_head(v, &mut tids) }?;
            let nrows_g = usize::from((*v.hdr).nrows);
            let mut ci: Vec<Vec<i64>> = vec![Vec::new(); nc];
            let mut cf: Vec<Vec<f64>> = vec![Vec::new(); nc];
            let mut cs: Vec<Vec<CStrCell>> = vec![Vec::new(); nc];
            let mut cn: Vec<Vec<bool>> = vec![Vec::new(); nc];
            let mut ct: Vec<Vec<u8>> = vec![Vec::new(); nc];
            for k in 0..nc {
                if want.is_some_and(|mask| !mask[k]) {
                    continue;
                }
                cn[k] = vec![false; m];
                ct[k] = vec![0u8; nrows_g];
                sift_rs_granule_tags(&*v, k as c_int, &mut ct[k])?;
                let kind = (*spec.kinds.add(k)) as u32;
                let (col, rp, mp, np) = (k as c_int, rows.as_ptr(), m as u16, cn[k].as_mut_ptr());
                if kind == SIFT_CELL_INT {
                    ci[k].resize(m, 0);
                    {
                        sift_rs_granule_point_ints(
                            &*v,
                            col,
                            sift_pg_base::guard::opt_slice(rp, usize::from(mp)),
                            &mut ci[k],
                            sift_pg_base::guard::opt_slice_mut(np, usize::from(mp)),
                        )
                    }?;
                } else if kind == SIFT_CELL_F8 {
                    cf[k].resize(m, 0.0);
                    {
                        sift_rs_granule_point_f8(
                            &*v,
                            col,
                            sift_pg_base::guard::opt_slice(rp, usize::from(mp)),
                            &mut cf[k],
                            sift_pg_base::guard::opt_slice_mut(np, usize::from(mp)),
                        )
                    }?;
                } else {
                    let z = CStrCell { p: ptr::null(), len: 0, isnull: true };
                    cs[k].resize(m, z);
                    {
                        sift_rs_granule_point_strs(
                            &*v,
                            col,
                            sift_pg_base::guard::opt_slice(rp, usize::from(mp)),
                            &mut cs[k],
                        )
                    }?;
                }
            }
            let mut cells = vec![<CSiftCell as sift_pg_base::zero::FromZeros>::new_zeroed(); nc];

            for j in 0..m {
                for k in 0..nc {
                    if want.is_some_and(|mask| !mask[k]) {
                        cells[k] = sift_pg_base::zero::FromZeros::new_zeroed();
                        cells[k].isnull = true;
                    } else {
                        let kind = ({ *spec.kinds.add(k) }) as u32;
                        let mut c = <CSiftCell as sift_pg_base::zero::FromZeros>::new_zeroed();
                        c.tag = ct[k][usize::from(rows[j])];
                        c.isnull = if kind == SIFT_CELL_STR { cs[k][j].isnull } else { cn[k][j] };
                        if kind == SIFT_CELL_STR {
                            c.s = cs[k][j].p;
                            c.slen = cs[k][j].len;
                        } else {
                            c.i = if !ci[k].is_empty() { ci[k][j] } else { 0 };
                            c.f = if !cf[k].is_empty() { cf[k][j] } else { 0.0 };
                        }
                        if c.tag != 0 {
                            let found =
                                sift_rs_granule_exc_payload_in(v, k as c_int, c_int::from(rows[j]), &mut ers[k])?;
                            (c.xp, c.xplen) =
                                found.map_or((ptr::null(), 0), |pay| (pay.as_ptr().cast(), pay.len() as u32));
                        }
                        cells[k] = c;
                    }
                }
                let key = crate::storage::l0::rowbuf::buf::pack_row_key(spec, &cells, Some(tids[lo + j]))?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(old);
                { sift_r3_rowbuf_add(rb, tids[lo + j], FROZEN_XID, 0, 0, key.as_ptr(), cells.as_ptr(), ptr::null()) }?;
                drop(_old_mcxt);
            }
            Ok(())
        })();
        for er in &mut ers {
            sift_exc_reader_close(er);
        }
        drop(_mcxt);
        drop(tmp);
        res
    }
}
impl ProjIo {
    pub(crate) unsafe fn key_window(
        &self,
        spec: &CSiftPartSpec,
        key_lo: i64,
        key_hi: i64,
    ) -> Result<(c_int, c_int), SiftError> {
        unsafe {
            let col = c_int::from(*spec.sort_cols);
            let mut len: c_int = 0;
            { sift_rs_granule_chunk_len(&self.view, col, &mut len) }?;
            let sz = len.max(1) as usize;
            let mut iv = vec![0i64; sz];
            let mut nv = vec![false; sz];
            let mut tv = vec![0u8; sz];
            { sift_rs_granule_ints(&self.view, col, &mut iv, &mut nv) }?;
            sift_rs_granule_tags(&self.view, col, &mut tv)?;
            let n = len.max(0) as usize;
            Ok(sift_f2_l0::proj_algo::window_rows(&iv[..n], &nv[..n], &tv[..n], key_lo, key_hi))
        }
    }

    pub(crate) unsafe fn load(
        &mut self,
        gcx: &sift_abi::HostMemCtx,
        spec: &CSiftPartSpec,
        remap: Option<&CSiftColRemap>,
        want: Option<&[bool]>,
        rows: core::ops::Range<c_int>,
        use_point: bool,
        release_rec: bool,
    ) -> Result<RowBufGuard, SiftError> {
        unsafe {
            let mut rb = rowbuf_new_in_cx(gcx, spec)?;
            if use_point {
                proj_add_window(&self.view, spec, want, &mut rb, rows.start as usize, rows.end as usize)?;
            } else {
                sift_r3_rowbuf_add_granule_ex(
                    &mut rb,
                    &self.view,
                    ptr::null(),
                    spec,
                    &[],
                    remap.map_or(ptr::null(), ptr::from_ref),
                    rows.start,
                    rows.end,
                    want.map_or(ptr::null(), <[bool]>::as_ptr),
                )?;
            }
            if release_rec && !self.rec.is_null() {
                sift_host_free(self.rec);
                self.rec = ptr::null_mut();
            }
            Ok(rb)
        }
    }
}
pub(crate) unsafe fn sift_r3_proj_dv_dead(io: &mut ProjIo, row: u16, backward: bool) -> bool {
    unsafe {
        let mut dead = false;
        if backward && !io.dgc.gran.is_null() {
            let _ = sift_dv_find(io.dgc.gran, row, &mut dead);
        } else {
            dead = !{ sift_f2d_dv_cursor_find((&raw mut io.dgc).cast(), c_int::from(row)) }.is_null();
        }
        dead
    }
}
