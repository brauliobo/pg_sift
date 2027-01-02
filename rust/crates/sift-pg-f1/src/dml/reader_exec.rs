use crate::abi::F1SchemaView;
use crate::abi::consts::{SCV_CODE, SCV_I32, SCV_I64};
use crate::abi::src::SiftDirSnapshotC;
use crate::abi::ws::{SiftSrcDictC, SiftSrcSelC, SiftSrcUnitC};
use crate::common::align8 as maxalign;
use crate::consts::{CASHOID, SCL_SCALAR, SCV_F64, SIFT_SRCZONE_MAX};
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::src_zone::{SiftColPruneC, SiftSrcConstC, SiftSrcZoneTestsC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::dml::bulk::wbuf_batch;
use crate::dml::c_prims::{box_in_mcxt, dir_off, mcxt_delete};
use crate::dml::core::{load_wbuf_rs, refresh};
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::gscan_exec::VisArg;
use crate::dml::gscan_exec::schema_of_rs;
use crate::dml::leaf::{CSiftTblSeg, SIFT_SB_PAGES, SIFT_SEG_IMMUTABLE, SIFT_SRC_MAX_RDIMS};
use crate::dml::seg_layout::layout_of_rs;
use crate::dml::vac_exec::{auto_defrag_tick, scan_note};
use crate::dml::versions::SegmentVersions;
use crate::host::sift_col_def_typid;
use crate::reader::sift_f1_units_pruned;
use crate::scan::source::ops::sift_col_heap_sbs;
use crate::store::pages::f1_pages;
use crate::store::types::CSiftSegEntry;
use crate::store_run::sel::sift_srcsel_rows_left;
use crate::table::col::dict::SiftColValueC;
use sift_abi::bits::mask_words;
use sift_abi::ffi::CItemPointerData;

use crate::dml::c_prims::ChildCtx;
use crate::table::common::{TABLE_ERR_INTERNAL, cstr_str, pg_alloc_in, raise_pg_err, tbl_pg_val, tbl_pg_void};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC};
use sift_abi::handles::SiftSrcPrune;
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, INTERVALOID, INVALID_OID, JSONBOID, NUMERICOID, TIMEOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_f1_store::dml_scan_reader_abi_types::CSiftWbufSpan;
use sift_f1_store::ws_abi_types::SiftAggGranCountsC;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f1::read_plan::{wbuf_has, wbuf_window};
use std::ffi::CString;

const _: () = assert!(offset_of!(SiftAggGranCountsC, pruned_zone) == 8);
const ZERO_DICT: SiftSrcDictC = SiftSrcDictC {
    id: ptr::null(),
    n: 0,
    off: ptr::null(),
    bytes: ptr::null(),
    order: None,
    octx: ptr::null(),
    get: None,
    full: None,
    gctx: ptr::null(),
};
const ZERO_CONST: SiftSrcConstC = SiftSrcConstC { unknown: false, isnull: false, v: 0 };
const ZERO_ZONES: SiftSrcZoneTestsC = SiftSrcZoneTestsC {
    zfor: ptr::null(),
    zone: ptr::null_mut(),
    nzone: 0,
    zpred: ptr::null_mut(),
    nzpred: 0,
    zvals: [ptr::null(); SIFT_SRCZONE_MAX],
};
#[repr(C)]
pub(crate) struct TblViewHdr {
    nwbuf: c_int,
    _pad: u32,
    dir_len: usize,
}
#[inline]
fn dir_bytes_rs(dir: &SiftDirSnapshotC) -> usize {
    dir_off::SEGS + (dir.nsegs.max(0) as usize) * size_of::<CSiftSegEntry>()
}
pub(crate) struct TblPartRs<'a> {
    pub schema: F1SchemaView<'a>,
    pub(super) src: super::stor_direct::F1Source<'a>,
    pub col: Vec<c_int>,
    pub leaf_of_col: Vec<c_int>,
    tests: SiftSrcZoneTestsC,
    zones: &'a [SiftColPruneC],
    preds: &'a [crate::core::ctest::SiftColPredC],
    pub unit: crate::abi::ws::SiftColUnitC,
    pub have: bool,
}
pub(crate) struct Reader<'a> {
    pub rel: &'a HostRel,
    pub st: &'a F1TblRel,
    pub cxt: &'a HostMemCtx,
    pub dir: &'a SiftDirSnapshotC,
    visibility: Box<VisArg<'a>>,
    lay: &'a SiftSrcLayoutC,
    pub(super) leaves: &'a [SiftSrcLeafC],
    pub sel: SiftSrcSelC<'a>,
    pub dict: Vec<SiftSrcDictC>,
    pub adict: Vec<SiftSrcDictC>,
    pub absent: Vec<SiftSrcConstC>,
    pub(super) buf: Vec<Option<super::reader_io::LeafBuffer<'a>>>,
    pub wcxt: Vec<Option<ChildCtx<'a>>>,
    pub wseq: u64,
    pub hcx: Option<ChildCtx<'a>>,
    pub hdict: SiftSrcDictC,
    pub rdict: [SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
    pub(super) parts: Vec<TblPartRs<'a>>,
    wb: Vec<(u32, ChildCtx<'a>)>,
    pub range_hi: u32,
    pub win_hi: u32,
    pub(super) last: Option<usize>,
}
impl<'a> Reader<'a> {
    pub(super) fn active(&self) -> Result<&TblPartRs<'a>, SiftError> {
        self.last.and_then(|k| self.parts.get(k)).ok_or_else(|| SiftError::invariant("no active table reader part"))
    }
    pub(super) fn active_column(&self, leaf: c_int) -> Result<Option<(&TblPartRs<'a>, c_int)>, SiftError> {
        let part = self.active()?;
        let col = part.col[leaf as usize];
        Ok((col >= 0).then_some((part, col)))
    }
}
pub(super) fn current<'s, 'a>(
    parts: &'s mut [TblPartRs<'a>],
    last: Option<usize>,
) -> Result<&'s mut TblPartRs<'a>, SiftError> {
    last.and_then(|k| parts.get_mut(k)).ok_or_else(|| SiftError::invariant("no active table reader part"))
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn sift_f1_tbl_layout(rel: &HostRel) -> *mut SiftSrcLayoutC {
    unsafe { tbl_pg_val(rel.as_ptr(), || table_layout(rel).map(|lay| lay.as_ptr())) }
}
pub(crate) fn table_layout(rel: &HostRel) -> Result<sift_pg_base::pg::borrow::PgRef<'_, SiftSrcLayoutC>, SiftError> {
    unsafe {
        let st = tbl_rel(rel)?;
        let l = layout_of_rs(rel, st)?;
        let sv = l.view().schema;
        let schema = sv.raw();
        let desc = crate::table::f2::leaf_fast::relation_desc(rel);
        let natts = crate::table::f2::leaf_fast::natts(desc) as c_int;
        let lay = pg_alloc_in(ptr::null_mut(), size_of::<SiftSrcLayoutC>(), true)?.cast::<SiftSrcLayoutC>();
        let mut attexprs = ptr::null_mut();
        let mut attalias = ptr::null_mut();
        for k in 1..=natts {
            let va = crate::table::f2::pg::column_expr(rel.as_ptr(), k)?;
            attexprs = crate::table::f2::pg::append(attexprs, va.variable.cast())?;
            attalias = crate::table::f2::pg::append(attalias, va.expression.cast())?;
        }
        let nleaves = (schema.ncols_raw() - 1).max(0) as usize;
        let leaves =
            pg_alloc_in(ptr::null_mut(), nleaves.max(1) * size_of::<SiftSrcLeafC>(), true)?.cast::<SiftSrcLeafC>();
        lay.write(SiftSrcLayoutC {
            heapoid: crate::table::leaf::rel_id(&rel),
            is_table: true,
            natts,
            attexprs: attexprs.cast(),
            attalias: attalias.cast(),
            nleaves: nleaves as c_int,
            leaf: leaves,
        });

        let leaves_sl = opt_slice_mut(leaves, nleaves);
        for (i, (def, lf)) in sv.cols().iter().take(nleaves).zip(leaves_sl.iter_mut()).enumerate() {
            if def.attno > 0 && !def.path_bytes().is_empty() {
                crate::dml::stor_direct::src_def_leaf(i, sv.cols(), desc, lf)?;
                continue;
            }
            let typid = sift_col_def_typid(desc, def);
            let is_wide_t = crate::table::f2::pg::wide_type(typid)?;
            let wide = is_wide_t && def.store != SIFT_COLS_INT;
            let att_info = crate::table::f2::leaf_fast::tuple_attr(i64::from(def.attno), desc)?;
            let attlen = att_info.length as i64;
            let vt = match def.store {
                SIFT_COLS_INT => {
                    if def.col_type == SIFT_COLT_NUMERIC || attlen == 8 {
                        SCV_I64
                    } else {
                        SCV_I32
                    }
                }
                SIFT_COLS_F4 | SIFT_COLS_F8 => SCV_F64,
                SIFT_COLS_STR => SCV_CODE,
                _ => SCV_I64,
            };
            let wtypid =
                if typid == CASHOID || typid == INTERVALOID || (typid == NUMERICOID && def.store == SIFT_COLS_VAR) {
                    typid
                } else {
                    INVALID_OID
                };
            lf.id = i as c_int;
            lf.attno = c_int::from(def.attno);
            lf.parent = -1;
            lf.kind = SCL_SCALAR;
            lf.vtype = if wide { SCV_CODE } else { vt };
            lf.typid = typid;
            lf.wide = wide;
            lf.wtypid = wtypid;
            lf.scale = c_int::from(def.scale);
            lf.lossy = !wide && def.store == SIFT_COLS_VAR;
            if typid == JSONBOID {
                let anm = cstr_str(att_info.name.cast());
                let cp = CString::new(format!("{anm}#present")).unwrap_or_default();
                let cp_bytes = cp.as_bytes_with_nul();
                let buf = pg_alloc_in(ptr::null_mut(), cp_bytes.len(), false)?;
                opt_slice_mut(buf, cp_bytes.len()).copy_from_slice(cp_bytes);
                lf.colpath = buf.cast();
                let nm = b"#present\0";
                let nm_dst: *mut u8 = lf.name.as_mut_ptr().cast();
                opt_slice_mut(nm_dst, nm.len()).copy_from_slice(nm);
            }
        }
        sift_pg_base::pg::borrow::PgRef::from_raw(lay).ok_or_else(|| SiftError::invariant("missing table layout"))
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_open(
    heap: &HostRel,
    _index: Option<&HostRel>,
    snapshot: Option<&HostSnap>,
    mcxt: &HostMemCtx,
    view: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) -> *mut c_void {
    unsafe {
        tbl_pg_val(heap.as_ptr(), || {
            let snap = snapshot.ok_or_else(|| SiftError::invariant("missing snapshot"))?;
            open_reader(
                heap,
                snap,
                mcxt,
                view.and_then(|v| sift_pg_base::pg::borrow::PgRef::from_raw(v.as_ptr().cast())),
            )
            .map(|p| core::ptr::from_mut(p).cast())
        })
    }
}
pub(crate) fn open_reader<'a>(
    heap: &'a HostRel,
    snapshot: &'a HostSnap,
    mcxt: &'a HostMemCtx,
    view: Option<sift_pg_base::pg::borrow::PgRef<'_, TblViewHdr>>,
) -> Result<&'a mut Reader<'a>, SiftError> {
    // SAFETY: caller passes an open table, live snapshot, memory context, and optional view buffer.
    unsafe {
        let host = heap;
        let st = tbl_rel(host)?;
        auto_defrag_tick(host, st)?;
        refresh(host, st)?;
        scan_note(host, st)?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt.as_ptr());
        let open_res: Result<&'a mut Reader<'a>, SiftError> = (|| {
            let reg_snap = crate::table::f2::pg::register_snapshot(snapshot.as_ptr())?;
            let relid = u64::from(crate::table::leaf::rel_id(&heap));
            let sel = SiftSrcSelC::new(mcxt, relid as u32);
            crate::table::f2::pg::count_scan(heap.as_ptr())?;
            let (dir, wbuf): (*mut SiftDirSnapshotC, Vec<CSiftTblSeg>) = if let Some(view) = view {
                let vh = &*view.as_ptr();
                let d = pg_alloc_in(mcxt.as_ptr(), vh.dir_len, false)?;
                let src_dir: *const u8 = view.as_ptr().cast::<u8>().add(size_of::<TblViewHdr>());
                opt_slice_mut(d, vh.dir_len).copy_from_slice(opt_slice(src_dir, vh.dir_len));
                let nw = vh.nwbuf.max(0) as usize;
                let mut wb = vec![CSiftTblSeg::default(); nw];
                if nw > 0 {
                    let off = maxalign(size_of::<TblViewHdr>() + vh.dir_len);
                    let src_wb: *const CSiftTblSeg = view.as_ptr().byte_add(off).cast();
                    wb.copy_from_slice(opt_slice(src_wb, nw));
                }
                st.sync_view(heap, &*d.cast())?;
                (d.cast(), wb)
            } else {
                st.tomb_sync_all_res(host, false)?;
                let d = crate::table::f2::pg::dir_copy(st.directory().as_ptr().cast())?.cast::<SiftDirSnapshotC>();
                let mut wb = st.wbufs_copy();
                let pages = f1_pages(host);
                for s in &mut wb {
                    load_wbuf_rs(&pages, s)?;
                }
                (d, wb)
            };
            let nsegs = (*dir).nsegs.max(0) as usize;
            let entries: &[CSiftSegEntry] = opt_slice((*dir).segs().as_ptr().cast(), nsegs);
            let versions = SegmentVersions::build(host, st, entries, mcxt)?;
            let (mut wbuf_lo, mut wbuf_hi) = (u32::MAX, 0u32);
            for s in &wbuf {
                if s.npages > 0 {
                    wbuf_lo = wbuf_lo.min((s.vbase / u64::from(SIFT_SB_PAGES)) as u32);
                    wbuf_hi = wbuf_hi.max(((s.vbase + u64::from(s.npages) - 1) / u64::from(SIFT_SB_PAGES)) as u32);
                }
            }
            let lay = &*table_layout(heap)?.as_ptr();
            let nl = lay.nleaves.max(0) as usize;
            let leaves_sl = opt_slice(lay.leaf, nl);
            let desc = crate::table::f2::leaf_fast::relation_desc(heap);
            let mut absent = vec![ZERO_CONST; nl.max(1)];
            for (ab, lf) in absent.iter_mut().zip(leaves_sl) {
                if !lf.path.is_null() || lf.parent >= 0 {
                    ab.unknown = true;
                    continue;
                }
                let ma = crate::table::f2::pg::missing_attr(ptr::from_ref(desc).cast_mut(), lf.attno)?;
                ab.isnull = ma.is_null;
                let nm = cstr_str(lf.name.as_ptr());
                if nm == "#present" {
                    ab.v = i64::from(!ma.is_null);
                } else if !ma.is_null && !lf.wide && (lf.vtype == SCV_I32 || lf.vtype == SCV_I64) {
                    let d = ma.datum as u64;
                    ab.v = match lf.typid {
                        INT2OID => (d as i16) as i64,
                        INT4OID | DATEOID => (d as i32) as i64,
                        BOOLOID => i64::from((d & 0xFF) != 0),
                        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | TIMEOID | CASHOID => d as i64,
                        NUMERICOID => crate::table::f2::pg::numeric_key(d as usize, lf.scale)?,
                        _ => (d as u32 as i32) as i64,
                    };
                }
            }
            let t = box_in_mcxt(
                mcxt,
                Reader {
                    rel: host,
                    st,
                    cxt: mcxt,
                    dir: &*dir,
                    visibility: Box::new(VisArg {
                        rel: host,
                        buffered: wbuf_lo..=wbuf_hi,
                        st,
                        snapshot: reg_snap.cast::<HostSnap>().as_ref(),
                        pages: core::cell::RefCell::new(super::versions::PageState { wbuf, versions }),
                    }),
                    lay,
                    leaves: leaves_sl,
                    sel,
                    dict: vec![ZERO_DICT; nl],
                    adict: vec![ZERO_DICT; nl],
                    absent,
                    buf: (0..nl).map(|_| None).collect(),
                    wcxt: (0..nl).map(|_| None).collect(),
                    wseq: 0,
                    hcx: None,
                    hdict: ZERO_DICT,
                    rdict: [ZERO_DICT; SIFT_SRC_MAX_RDIMS],
                    parts: Vec::new(),
                    wb: Vec::new(),
                    range_hi: 0,
                    win_hi: 0,
                    last: None,
                },
            )?;
            let vis = t.visibility.callbacks();
            let sbs = ((*dir).meta[5] / u64::from(SIFT_SB_PAGES) + 1) as u32;
            let cur_sv = layout_of_rs(host, st)?.view().schema;
            let mut layouts = vec![None; nsegs.max(1)];
            for (i, ds) in entries.iter().enumerate() {
                if ds.kind == SIFT_SEG_IMMUTABLE {
                    layouts[i] = Some(schema_of_rs(host, st, ds)?);
                }
            }

            let cur_cols = cur_sv.cols();
            for pass in -1isize..(nsegs as isize) {
                let Some(sc) = (if pass < 0 { Some(cur_sv.raw()) } else { layouts[pass as usize] }) else {
                    continue;
                };
                let sc_hash = sc.hash;
                if t.parts.iter().any(|p| p.schema.raw().hash == sc_hash) {
                    continue;
                }
                let src =
                    crate::dml::stor_direct::col_open_table(host, sc, &*dir, &layouts, &vis, mcxt, u64::from(sbs))?;
                let sc_sv = F1SchemaView::from_ref(&*sc);
                let sc_cols = sc_sv.cols();
                let mut col = vec![-1i32; nl];
                let mut leaf_of_col = vec![-1i32; sc_cols.len()];
                for (i, want) in cur_cols.iter().take(nl).enumerate() {
                    let w_path = want.path().and_then(|p| p.to_str().ok()).unwrap_or("");
                    let mut found = -1i32;
                    for (j, have) in sc_cols.iter().enumerate() {
                        let h_path = have.path().and_then(|p| p.to_str().ok()).unwrap_or("");
                        if have.attno != want.attno || h_path != w_path {
                            continue;
                        }
                        if want.attno > 0 && !w_path.is_empty() {
                            if have.kind == want.kind && have.store == want.store && have.col_type == want.col_type {
                                found = j as i32;
                                break;
                            }
                            continue;
                        }
                        if have.store != want.store && !(have.store == SIFT_COLS_VAR && want.store == SIFT_COLS_STR) {
                            return Err(raise_pg_err(
                                TABLE_ERR_INTERNAL,
                                &format!(
                                    "sift_table: a segment holds column {} in another storage than the table's",
                                    want.attno
                                ),
                                None,
                                None,
                            ));
                        }
                        found = j as i32;
                        break;
                    }
                    col[i] = found;
                    if found >= 0 {
                        leaf_of_col[found as usize] = i as i32;
                    }
                }
                t.parts.push(TblPartRs {
                    schema: sc_sv,
                    src,
                    col,
                    leaf_of_col,
                    tests: ZERO_ZONES,
                    zones: &[],
                    preds: &[],
                    unit: crate::abi::ws::SiftColUnitC::default(),
                    have: false,
                });
            }
            Ok(t)
        })();
        drop(_old_mcxt);
        #[cfg(feature = "testing")]
        if open_res.is_ok() {
            crate::leaf::pg::open_gate()?;
        }
        open_res
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_view_size(t: sift_pg_base::pg::borrow::PgRef<'_, c_void>) -> usize {
    let t = unsafe { &mut *t.as_ptr().cast::<Reader<'_>>() };
    let dlen = dir_bytes_rs(t.dir);
    maxalign(size_of::<TblViewHdr>() + dlen) + size_of_val(t.visibility.pages.get_mut().wbuf.as_slice())
}
pub(crate) extern "C" fn sift_rs_f1_rdr_view_export(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    buf: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
) {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();

        let dlen = dir_bytes_rs(t.dir);
        let buf = buf.as_ptr().cast::<u8>();
        let pages = t.visibility.pages.get_mut();
        buf.cast::<TblViewHdr>().write(TblViewHdr { nwbuf: pages.wbuf.len() as c_int, dir_len: dlen, _pad: 0 });
        let src_dir: *const u8 = ptr::from_ref(t.dir).cast();
        opt_slice_mut(buf.add(size_of::<TblViewHdr>()), dlen).copy_from_slice(opt_slice(src_dir, dlen));
        if !pages.wbuf.is_empty() {
            let off = maxalign(size_of::<TblViewHdr>() + dlen);
            let dst_wb: *mut CSiftTblSeg = buf.byte_add(off).cast();
            opt_slice_mut(dst_wb, pages.wbuf.len()).copy_from_slice(&pages.wbuf);
        }
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_close(t: sift_pg_base::pg::borrow::PgRef<'_, c_void>) {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();

        tbl_pg_void(ptr::null_mut(), || {
            for p in &t.parts {
                crate::dml::stor_direct::col_close(&p.src)?;
            }
            crate::table::f2::pg::unregister_snapshot(
                t.visibility.snapshot.ok_or_else(|| SiftError::invariant("missing registered snapshot"))?.as_ptr(),
            )?;
            Ok(())
        });
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_pruned(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    out_c: &mut SiftAggGranCountsC,
) {
    unsafe {
        let t = &*t.as_ptr().cast::<Reader<'_>>();

        for p in &t.parts {
            sift_f1_units_pruned(&*p.src.raw.as_ptr(), out_c);
        }
        out_c.pruned_zone += t.sel.units_skipped as u64;
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_source_layout(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
) -> *const SiftSrcLayoutC {
    let t = unsafe { &*t.as_ptr().cast::<Reader<'_>>() };
    t.lay
}
pub(crate) extern "C" fn sift_rs_f1_rdr_nsb(t: sift_pg_base::pg::borrow::PgRef<'_, c_void>) -> u32 {
    unsafe {
        let t = &*t.as_ptr().cast::<Reader<'_>>();

        if t.parts.is_empty() {
            return 0;
        }
        sift_col_heap_sbs(&*t.parts[0].src.raw.as_ptr())
    }
}
// PostgreSQL deletes children before running the parent callback that drops Reader.
pub(super) fn reader_context(parent: &HostMemCtx, window: bool) -> Result<ChildCtx<'_>, SiftError> {
    let child: *mut HostMemCtx = if window {
        crate::table::f2::pg::window_context(parent.as_ptr().cast())?.cast()
    } else {
        crate::table::f2::pg::alloc_context(parent.as_ptr().cast(), true)?.cast()
    };
    // SAFETY: the child is live for the reader, except batches retired after their last use.
    super::c_prims::child_ctx(unsafe { sift_pg_base::pg::PgMemCtx::from_owned(child) })
}
fn begin_window_rs(t: &mut Reader<'_>, sb_lo: u32) -> Result<(), SiftError> {
    let spans: Vec<CSiftWbufSpan> = t
        .visibility
        .pages
        .get_mut()
        .wbuf
        .iter()
        .map(|s| CSiftWbufSpan { vbase: s.vbase, count: s.npages, _pad: 0 })
        .collect();
    let sb_hi = wbuf_window(&spans, sb_lo, t.range_hi, u64::from(SIFT_SB_PAGES));
    let has_wb = wbuf_has(&spans, sb_lo, u64::from(SIFT_SB_PAGES));
    crate::dml::stor_direct::col_drop_batches(&t.parts[0].src, u64::from(sb_lo), u64::from(sb_hi))?;
    let mut kept = Vec::with_capacity(t.wb.len());
    for (sb, cx) in t.wb.drain(..) {
        if sb >= sb_lo && sb < sb_hi {
            kept.push((sb, cx));
        } else {
            // SAFETY: `cx` is a retired write-buffer batch context owned by `t`.
            unsafe { mcxt_delete(core::mem::ManuallyDrop::into_inner(cx).into_raw())? };
        }
    }
    t.wb = kept;
    let fed = t.wb.iter().any(|&(sb, _)| sb == sb_lo);
    if has_wb && !fed {
        let cx = reader_context(t.cxt, false)?;
        // SAFETY: the reader keeps its table open, with its state, and `cx` was just created.
        let batch = wbuf_batch(t.rel, t.st, &mut t.visibility.pages.get_mut().wbuf, sb_lo, cx.mcxt())?;
        // SAFETY: the reader retains the batch context for the entire window.
        crate::dml::stor_direct::col_add_batches(&t.parts[0].src, batch)?;
        t.wb.push((sb_lo, cx));
    }
    for p in &mut t.parts {
        crate::dml::stor_direct::begin_filtered_zones(&p.src, p.preds, p.zones, sb_lo, sb_hi)?;
        p.have = crate::dml::stor_direct::col_next(&p.src, &mut p.unit)?;
    }
    t.win_hi = sb_hi;
    t.last = None;
    Ok(())
}
pub(crate) extern "C" fn sift_rs_f1_rdr_begin(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    sb_lo: u32,
    sb_hi: u32,
    prune: Option<sift_pg_base::pg::borrow::PgRef<'_, SiftSrcPruneC>>,
    nprune: c_int,
) {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();
        let prune = prune.and_then(|p| p.as_ptr().cast::<SiftSrcPrune>().as_ref());

        tbl_pg_void(ptr::null_mut(), || {
            // The predicate cache belongs to the reader context and changes only on begin.
            let mut out = vec![crate::core::ctest::SiftColPredC::default(); SIFT_SRCZONE_MAX];
            for p in &mut t.parts {
                p.preds = &[];
                p.zones = &[];
                let np = crate::table::f2::pg::zone_preds(
                    (&raw mut p.tests).cast(),
                    t.cxt.as_ptr(),
                    p.col.as_mut_ptr(),
                    t.absent.as_mut_ptr().cast(),
                    prune.map_or(ptr::null_mut(), SiftSrcPrune::as_ptr).cast(),
                    out.as_mut_ptr().cast(),
                    nprune.max(0),
                )?;
                p.preds = opt_slice(p.tests.zpred, np as usize);
                p.zones = opt_slice(p.tests.zone, p.tests.nzone.max(0) as usize);
            }
            t.range_hi = sb_hi;
            begin_window_rs(t, sb_lo)
        });
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_next(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    unit: &mut SiftSrcUnitC,
) -> bool {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();
        tbl_pg_val(ptr::null_mut(), || {
            let Some(next) = next_unit(t)? else { return Ok(false) };
            *unit = next;
            Ok(true)
        })
    }
}
fn next_unit(t: &mut Reader<'_>) -> Result<Option<SiftSrcUnitC>, SiftError> {
    loop {
        t.sel.compact = false;
        if let Some(last) = t.last {
            let lp = &mut t.parts[last];
            lp.have = crate::dml::stor_direct::col_next(&lp.src, &mut lp.unit)?;
        }
        t.last = sift_table_f1::core_gscan_engine::reader_pick_min_sb_part(
            t.parts.iter().map(|part| part.have.then_some(part.unit.sb)),
        );
        let Some(bk) = t.last else {
            if t.win_hi < t.range_hi {
                begin_window_rs(t, t.win_hi)?;
                continue;
            }
            return Ok(None);
        };
        let best = &mut t.parts[bk];
        let Some(nrow) = crate::dml::stor_direct::selection_unit(&mut t.sel, &mut best.unit)? else {
            continue;
        };
        return Ok(Some(SiftSrcUnitC { sb: best.unit.sb, nrow: nrow as c_int, nsu: best.unit.nsu }));
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_select(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    keep: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();
        t.sel.set_keep(keep.and_then(|p| p.as_ptr().cast::<sift_pg_base::abi::engine::SiftFilter>().as_ref()))
    };
}
pub(crate) extern "C" fn sift_f1_tbl_dict_match(
    reader: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    _unit: &SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: &SiftColValueC,
    lut: Option<sift_pg_base::pg::borrow::PgRef<'_, u64>>,
) -> bool {
    unsafe {
        let reader = &*reader.as_ptr().cast::<Reader<'_>>();
        let lut = lut.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);

        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = reader.active_column(leaf)? else {
                return Ok(false);
            };
            crate::scan::read::ops::sift_rs_col_unit_dict_match(&p.unit, col, op, c, |n| {
                sift_pg_base::guard::opt_slice_mut(lut, n)
            })
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) extern "C" fn sift_f1_tbl_filter_text(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: &SiftColValueC,
    negate: bool,
    bits: Option<sift_pg_base::pg::borrow::PgRef<'_, u64>>,
    left: &mut bool,
) -> bool {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();
        let bits = opt_slice_mut(
            bits.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
            mask_words(unit.nrow as usize),
        );
        tbl_pg_val(ptr::null_mut(), || {
            let p = current(&mut t.parts, t.last)?;
            let col = p.col[leaf as usize];
            if t.sel.compact || col < 0 {
                return Ok(false);
            }
            let ok = crate::dml::stor_direct::col_unit_filter_inline_text(
                i64::from(col),
                &mut p.unit,
                c,
                bits,
                u64::from(op as u32),
                u64::from(negate),
            )?;
            if ok {
                *left = sift_srcsel_rows_left(bits);
            }
            Ok(ok)
        })
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_live(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    unit: &SiftSrcUnitC,
    bits: Option<sift_pg_base::pg::borrow::PgRef<'_, u64>>,
) {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();
        let words = mask_words((unit.nrow as u32) as usize);
        let bits = opt_slice_mut(bits.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr).cast(), words);
        tbl_pg_void(ptr::null_mut(), || {
            let part = current(&mut t.parts, t.last)?;
            crate::dml::stor_direct::srcsel_live(&mut t.sel, &mut part.unit, bits)
        });
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_vet(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    unit: &SiftSrcUnitC,
    bits: Option<sift_pg_base::pg::borrow::PgRef<'_, u64>>,
) {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();
        let bits = opt_slice_mut(
            bits.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr),
            mask_words(unit.nrow as usize),
        );
        tbl_pg_void(ptr::null_mut(), || {
            let part = current(&mut t.parts, t.last)?;
            crate::dml::stor_direct::srcsel_vet(&mut t.sel, &mut part.unit, bits)
        });
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_vet_needed(
    reader: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    _unit: &SiftSrcUnitC,
) -> bool {
    unsafe {
        let reader = &*reader.as_ptr().cast::<Reader<'_>>();
        tbl_pg_val(ptr::null_mut(), || crate::dml::stor_direct::srcsel_vet_needed(&reader.active()?.unit))
    }
}
pub(crate) extern "C" fn sift_rs_f1_rdr_tids(
    t: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    _unit: &SiftSrcUnitC,
    rows: Option<sift_pg_base::pg::borrow::PgRef<'_, u32>>,
    n: c_int,
    tids: Option<sift_pg_base::pg::borrow::PgRef<'_, CItemPointerData>>,
) {
    unsafe {
        let t = &mut *t.as_ptr().cast::<Reader<'_>>();
        tbl_pg_void(ptr::null_mut(), || {
            let p = current(&mut t.parts, t.last)?;
            let n = n.max(0) as usize;
            crate::dml::stor_direct::col_row_tids(
                &p.unit,
                &t.sel,
                opt_slice(rows.map_or(ptr::null(), |p| p.as_ptr().cast_const()), n),
                opt_slice_mut(tids.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr), n),
            )
        });
    }
}
