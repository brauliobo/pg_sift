use crate::abi::F1SchemaView;
use crate::abi::consts::{SCV_CODE, SCV_I32, SCV_I64};
use crate::abi::src::{SiftColSourceC, SiftDirSnapshotC};
use crate::abi::ws::{SiftSrcDictC, SiftSrcLeafBufC, SiftSrcSelC, SiftSrcUnitC};
use crate::common::align8 as maxalign;
use crate::consts::{CASHOID, SCL_SCALAR, SCV_F64, SIFT_SRCZONE_MAX};
use crate::core::src_zone::{SiftSrcConstC, SiftSrcZoneTestsC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::dml::bulk::wbuf_batch;
use crate::dml::c_prims::{
    CSiftColUnitRaw, CSiftColVisibility, CSiftTblScanState, box_in_mcxt, dir_off, mcxt_create_default, mcxt_delete,
};
use crate::dml::core::{load_wbuf_rs, refresh};
use crate::dml::core_gscan::sift_rs_f1_reader_pick_part;
use crate::dml::core_orch::tbl_rel;
use crate::dml::leaf::{CSiftTblSeg, SIFT_SB_PAGES, SIFT_SEG_IMMUTABLE, SIFT_SRC_MAX_RDIMS};
use crate::dml::reader_io::{rdr_vis_pg_cb, rdr_vis_sb_cb, unit_part_col};
use crate::dml::seg_layout::{layout_of_rs, schema_of_rs};
use crate::dml::vac_exec::{auto_defrag_tick, scan_note};
use crate::dml::versions::SegmentVersions;
use crate::host::sift_col_def_typid;
use crate::reader::sift_f1_units_pruned;
use crate::scan::source::ops::sift_col_heap_sbs;
use crate::store::pages::f1_pages;
use crate::store::types::CSiftSegEntry;
use crate::store_run::sel::sift_srcsel_rows_left;
use crate::table::col::api::SiftColSchema;
use crate::table::common::{
    TABLE_ERR_INTERNAL, cstr_str, pg_alloc_in, raise_pg_err, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_OID, pfree, tbl_q};
use crate::tomb::entry::sift_tomb_sync_at;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC};
use sift_abi::handles::{SiftAggGranCounts, SiftColValue, SiftFilter, SiftSrcLayout, SiftSrcPrune, SiftSrcUnit};
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, INTERVALOID, INVALID_OID, JSONBOID, NUMERICOID, TIMEOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_abi::{HostMemCtx, HostRel, HostSnap, HostTableState};
use sift_f1_store::dml_scan_reader_abi_types::CSiftWbufSpan;
use sift_f1_store::ws_abi_types::SiftAggGranCountsC;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_col::host::types::SiftColSelC;
use sift_table_f1::read_plan::{wbuf_has, wbuf_window};
use std::ffi::CString;
const SIFT_COL_PRED_SIZE: usize = 32;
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
const ZERO_LBUF: SiftSrcLeafBufC =
    SiftSrcLeafBufC { cap: 0, data: ptr::null_mut(), isnull: ptr::null_mut(), ovf: ptr::null_mut() };
const ZERO_CONST: SiftSrcConstC = SiftSrcConstC { unknown: false, isnull: false, v: 0 };
const ZERO_SEL: SiftSrcSelC = SiftSrcSelC {
    keep: ptr::null(),
    compact: false,
    sel: SiftColSelC { n: 0, nwords: 0, count: 0, bits: ptr::null_mut() },
    nrow: 0,
    units_skipped: 0,
    mcxt: ptr::null_mut(),
    idx: ptr::null_mut(),
    idxcap: 0,
    heapoid: 0,
};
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
pub(crate) struct TblPartRs {
    pub schema: *const SiftColSchema,
    pub src: *mut SiftColSourceC,
    pub col: Vec<c_int>,
    pub leaf_of_col: Vec<c_int>,
    pub zones: Box<SiftSrcZoneTestsC>,
    pub unit: CSiftColUnitRaw,
    pub have: bool,
}
pub(crate) struct SiftF1TblRs {
    pub rel: *mut HostRel,
    pub st: *mut HostTableState,
    pub cxt: *mut HostMemCtx,
    pub snapshot: *mut HostSnap,
    pub dir: *mut SiftDirSnapshotC,
    pub wbuf: Vec<CSiftTblSeg>,
    pub vers: *mut c_void,
    pub wbuf_lo: u32,
    pub wbuf_hi: u32,
    pub ss: CSiftTblScanState,
    pub lay: *mut SiftSrcLayoutC,
    pub sel: SiftSrcSelC,
    pub dict: Vec<SiftSrcDictC>,
    pub adict: Vec<SiftSrcDictC>,
    pub absent: Vec<SiftSrcConstC>,
    pub buf: Vec<SiftSrcLeafBufC>,
    pub raw: Vec<bool>,
    pub wcxt: Vec<*mut HostMemCtx>,
    pub wseq: u64,
    pub hcx: *mut HostMemCtx,
    pub hdict: SiftSrcDictC,
    pub rdict: [SiftSrcDictC; SIFT_SRC_MAX_RDIMS],
    pub parts: Vec<Box<TblPartRs>>,
    pub wb: Vec<(u32, *mut HostMemCtx)>,
    pub prune: *const c_void,
    pub nprune: c_int,
    pub range_hi: u32,
    pub win_hi: u32,
    pub last: c_int,
}
impl SiftF1TblRs {
    #[inline]
    pub(crate) fn cxt_ref(&self) -> Option<&HostMemCtx> {
        // SAFETY: `self.cxt` is the owning memory context of this reader.
        unsafe { self.cxt.as_ref() }
    }
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_layout(rel: *mut HostRel) -> *mut SiftSrcLayout {
    // SAFETY: caller passes an open relation.
    unsafe {
        tbl_pg_ptr(rel, || {
            let st = tbl_rel(&*rel)?;
            let l = layout_of_rs(&*rel, st)?;
            let schema = &*(*l).schema.cast::<SiftColSchema>();
            let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
            let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as c_int;
            let lay = pg_alloc_in(ptr::null_mut(), size_of::<SiftSrcLayoutC>(), true)?.cast::<SiftSrcLayoutC>();
            let mut attexprs = ptr::null_mut();
            let mut attalias = ptr::null_mut();
            for k in 1..=natts {
                let va = crate::table::f2::pg::column_expr(rel, k)?;
                attexprs = crate::table::f2::pg::append(attexprs, va.variable.cast())?;
                attalias = crate::table::f2::pg::append(attalias, va.expression.cast())?;
            }
            let nleaves = (schema.ncols_raw() - 1).max(0) as usize;
            let leaves =
                pg_alloc_in(ptr::null_mut(), nleaves.max(1) * size_of::<SiftSrcLeafC>(), true)?.cast::<SiftSrcLeafC>();
            lay.write(SiftSrcLayoutC {
                heapoid: tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32,
                is_table: true,
                natts,
                attexprs: attexprs.cast(),
                attalias: attalias.cast(),
                nleaves: nleaves as c_int,
                leaf: leaves,
            });
            let sv = F1SchemaView::from_ref(schema);
            let leaves_sl = opt_slice_mut(leaves, nleaves);
            for (i, (def, lf)) in sv.cols().iter().take(nleaves).zip(leaves_sl.iter_mut()).enumerate() {
                if def.attno > 0 && !def.path.is_null() && *def.path != 0 {
                    crate::dml::stor_direct::src_def_leaf(
                        i as i64,
                        schema.cols_ptr().cast(),
                        desc.cast(),
                        ptr::from_mut(lf).cast(),
                    )?;
                    continue;
                }
                let typid = sift_col_def_typid(desc.cast(), ptr::from_ref(def).cast());
                let is_wide_t = crate::table::f2::pg::wide_type(typid)?;
                let wide = is_wide_t && def.store != SIFT_COLS_INT;
                let att_info = crate::table::f2::leaf_fast::tuple_attr(i64::from(def.attno), desc.cast())?;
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
                let wtypid = if typid == CASHOID
                    || typid == INTERVALOID
                    || (typid == NUMERICOID && def.store == SIFT_COLS_VAR)
                {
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
            Ok(lay)
        })
        .cast()
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_open(
    heap: *mut HostRel,
    _index: *mut HostRel,
    snapshot: *mut HostSnap,
    mcxt: *mut HostMemCtx,
    view: *const TblViewHdr,
) -> *mut SiftF1TblRs {
    // SAFETY: caller passes an open table, live snapshot, memory context, and optional view buffer.
    unsafe {
        tbl_pg_ptr(heap, || {
            let host = &*heap;
            let st = tbl_rel(host)?;
            auto_defrag_tick(host, st)?;
            refresh(host, st)?;
            scan_note(host, st)?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
            let open_res: Result<*mut SiftF1TblRs, SiftError> = (|| {
                let reg_snap = crate::table::f2::pg::register_snapshot(snapshot)?;
                let relid = tbl_q(Q_REL_OID, heap.cast(), ptr::null(), 0);
                let mut sel = ZERO_SEL;
                let _ = crate::dml::stor_direct::init_selection((&raw mut sel).cast(), mcxt, relid)?;
                crate::table::f2::pg::count_scan(heap)?;
                let (dir, mut wbuf): (*mut SiftDirSnapshotC, Vec<CSiftTblSeg>) = if let Some(vh) = view.as_ref() {
                    let d = pg_alloc_in(mcxt, vh.dir_len, false)?;
                    let src_dir: *const u8 = view.cast::<u8>().add(size_of::<TblViewHdr>());
                    opt_slice_mut(d, vh.dir_len).copy_from_slice(opt_slice(src_dir, vh.dir_len));
                    let nw = vh.nwbuf.max(0) as usize;
                    let mut wb = vec![CSiftTblSeg::default(); nw];
                    if nw > 0 {
                        let off = maxalign(size_of::<TblViewHdr>() + vh.dir_len);
                        let src_wb: *const CSiftTblSeg = view.byte_add(off).cast();
                        wb.copy_from_slice(opt_slice(src_wb, nw));
                    }
                    sift_tomb_sync_at(heap, st.tomb_ptr().cast(), d.cast());
                    (d.cast(), wb)
                } else {
                    st.tomb_sync_void(host, false);
                    let d = crate::table::f2::pg::dir_copy(st.dir.get().cast())?.cast::<SiftDirSnapshotC>();
                    let mut wb = st.wbufs_copy();
                    let pages = f1_pages(heap);
                    for s in &mut wb {
                        load_wbuf_rs(&pages, s)?;
                    }
                    (d, wb)
                };
                let vers: *mut c_void = SegmentVersions::build(host, st, &*dir, &*mcxt)?.cast();
                let (mut wbuf_lo, mut wbuf_hi) = (u32::MAX, 0u32);
                for s in &wbuf {
                    if s.npages > 0 {
                        wbuf_lo = wbuf_lo.min((s.vbase / u64::from(SIFT_SB_PAGES)) as u32);
                        wbuf_hi = wbuf_hi.max(((s.vbase + u64::from(s.npages) - 1) / u64::from(SIFT_SB_PAGES)) as u32);
                    }
                }
                let lay = sift_f1_tbl_layout(heap).cast::<SiftSrcLayoutC>();
                let nl = (*lay).nleaves.max(0) as usize;
                let leaves_sl = opt_slice((*lay).leaf, nl);
                let desc = crate::table::f2::leaf_fast::relation_desc(heap.cast());
                let mut absent = vec![ZERO_CONST; nl.max(1)];
                for (ab, lf) in absent.iter_mut().zip(leaves_sl) {
                    if !lf.path.is_null() || lf.parent >= 0 {
                        ab.unknown = true;
                        continue;
                    }
                    let ma = crate::table::f2::pg::missing_attr(desc.cast(), lf.attno)?;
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
                let nwbuf_c = wbuf.len() as c_int;
                let wbuf_ptr = if wbuf.is_empty() { ptr::null_mut() } else { wbuf.as_mut_ptr().cast() };
                let t_ptr = box_in_mcxt(
                    mcxt.as_ref(),
                    SiftF1TblRs {
                        rel: heap,
                        st: st.as_host(),
                        cxt: mcxt,
                        snapshot: reg_snap.cast(),
                        dir,
                        wbuf,
                        vers,
                        wbuf_lo,
                        wbuf_hi,
                        ss: CSiftTblScanState {
                            st: st.as_host().cast(),
                            wbuf: wbuf_ptr,
                            nwbuf: nwbuf_c,
                            _pad: 0,
                            vers,
                            snapshot: reg_snap.cast(),
                        },
                        lay,
                        sel,
                        dict: vec![ZERO_DICT; nl],
                        adict: vec![ZERO_DICT; nl],
                        absent,
                        buf: vec![ZERO_LBUF; nl],
                        raw: vec![false; nl],
                        wcxt: vec![ptr::null_mut(); nl],
                        wseq: 0,
                        hcx: ptr::null_mut(),
                        hdict: ZERO_DICT,
                        rdict: [ZERO_DICT; SIFT_SRC_MAX_RDIMS],
                        parts: Vec::new(),
                        wb: Vec::new(),
                        prune: ptr::null(),
                        nprune: 0,
                        range_hi: 0,
                        win_hi: 0,
                        last: -1,
                    },
                )?;
                let t = &mut *t_ptr;
                t.ss.wbuf = if t.wbuf.is_empty() { ptr::null_mut() } else { t.wbuf.as_mut_ptr().cast() };
                let mut vis = CSiftColVisibility {
                    sb: rdr_vis_sb_cb,
                    page: rdr_vis_pg_cb,
                    rows: ptr::null(),
                    arg: t_ptr.cast(),
                    stream: ptr::null(),
                };
                let sbs = ((*dir).meta[5] / u64::from(SIFT_SB_PAGES) + 1) as u32;
                let cur = (*layout_of_rs(host, st)?).schema.cast::<SiftColSchema>();
                let nsegs = (*dir).nsegs.max(0) as usize;
                let dir_segs: *const CSiftSegEntry = dir.add(1).cast();
                let mut layouts: Vec<*const SiftColSchema> = vec![ptr::null(); nsegs.max(1)];
                for (i, ds) in opt_slice(dir_segs, nsegs).iter().enumerate() {
                    if ds.kind == SIFT_SEG_IMMUTABLE {
                        layouts[i] = schema_of_rs(host, st, &*dir, i)?;
                    }
                }
                let cur_sv = F1SchemaView::from_ref(&*cur);
                let cur_cols = cur_sv.cols();
                for pass in -1isize..(nsegs as isize) {
                    let sc: *const SiftColSchema = if pass < 0 { cur } else { layouts[pass as usize] };
                    if sc.is_null() {
                        continue;
                    }
                    let sc_hash = (*sc).hash;
                    if t.parts.iter().any(|p| (*p.schema).hash == sc_hash) {
                        continue;
                    }
                    let src = core::ptr::with_exposed_provenance_mut::<SiftColSourceC>(
                        crate::dml::stor_direct::col_open_table(
                            heap,
                            sc.cast(),
                            dir.cast(),
                            layouts.as_mut_ptr().cast(),
                            (&raw mut vis).cast(),
                            mcxt,
                            u64::from(sbs),
                        )? as usize,
                    );
                    let sc_sv = F1SchemaView::from_ref(&*sc);
                    let sc_cols = sc_sv.cols();
                    let mut col = vec![-1i32; nl];
                    let mut leaf_of_col = vec![-1i32; sc_cols.len()];
                    for (i, want) in cur_cols.iter().take(nl).enumerate() {
                        let w_path = if want.path.is_null() { "" } else { cstr_str(want.path) };
                        let mut found = -1i32;
                        for (j, have) in sc_cols.iter().enumerate() {
                            let h_path = if have.path.is_null() { "" } else { cstr_str(have.path) };
                            if have.attno != want.attno || h_path != w_path {
                                continue;
                            }
                            if want.attno > 0 && !w_path.is_empty() {
                                if have.kind == want.kind && have.store == want.store && have.col_type == want.col_type
                                {
                                    found = j as i32;
                                    break;
                                }
                                continue;
                            }
                            if have.store != want.store && !(have.store == SIFT_COLS_VAR && want.store == SIFT_COLS_STR)
                            {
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
                    t.parts.push(Box::new(TblPartRs {
                        schema: sc,
                        src,
                        col,
                        leaf_of_col,
                        zones: Box::new(ZERO_ZONES),
                        unit: CSiftColUnitRaw::default(),
                        have: false,
                    }));
                }
                Ok(t_ptr)
            })();
            drop(_old_mcxt);
            #[cfg(feature = "testing")]
            if open_res.is_ok() {
                crate::leaf::pg::open_gate()?;
            }
            open_res
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_view_size(impl_ptr: *mut SiftF1TblRs) -> usize {
    // SAFETY: caller passes a live `SiftF1TblRs` owning `dir`.
    let (t, dlen) = unsafe {
        let t = &*impl_ptr;
        (t, dir_bytes_rs(&*t.dir))
    };
    maxalign(size_of::<TblViewHdr>() + dlen) + t.wbuf.len() * size_of::<CSiftTblSeg>()
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_view_export(impl_ptr: *mut SiftF1TblRs, buf: *mut u8) {
    // SAFETY: caller passes a live `SiftF1TblRs` and `buf` sized by `sift_rs_f1_rdr_view_size`.
    unsafe {
        let t = &*impl_ptr;
        let dlen = dir_bytes_rs(&*t.dir);
        let vh = &mut *buf.cast::<TblViewHdr>();
        vh.nwbuf = t.wbuf.len() as c_int;
        vh.dir_len = dlen;
        let src_dir: *const u8 = t.dir.cast();
        opt_slice_mut(buf.add(size_of::<TblViewHdr>()), dlen).copy_from_slice(opt_slice(src_dir, dlen));
        if !t.wbuf.is_empty() {
            let off = maxalign(size_of::<TblViewHdr>() + dlen);
            let dst_wb: *mut CSiftTblSeg = buf.byte_add(off).cast();
            opt_slice_mut(dst_wb, t.wbuf.len()).copy_from_slice(&t.wbuf);
        }
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_close(impl_ptr: *mut SiftF1TblRs) {
    // SAFETY: caller passes a live `SiftF1TblRs`.
    unsafe {
        let t = &mut *impl_ptr;
        tbl_pg_void(ptr::null_mut(), || {
            for p in &t.parts {
                crate::dml::stor_direct::col_close(p.src)?;
            }
            crate::table::f2::pg::unregister_snapshot(t.snapshot)?;
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_pruned(impl_ptr: *mut SiftF1TblRs, out: *mut SiftAggGranCounts) {
    // SAFETY: caller passes a live `SiftF1TblRs` and `SiftAggGranCountsC`.
    unsafe {
        let t = &*impl_ptr;
        let out_c = &mut *out.cast::<SiftAggGranCountsC>();
        for p in &t.parts {
            sift_f1_units_pruned(p.src, out_c);
        }
        out_c.pruned_zone += t.sel.units_skipped as u64;
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_source_layout(impl_ptr: *const SiftF1TblRs) -> *const SiftSrcLayout {
    // SAFETY: caller passes a live `SiftF1TblRs`.
    unsafe { (*impl_ptr).lay.cast() }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_nsb(impl_ptr: *mut SiftF1TblRs) -> u32 {
    // SAFETY: caller passes a live `SiftF1TblRs`.
    unsafe {
        let t = &*impl_ptr;
        if t.parts.is_empty() {
            return 0;
        }
        sift_col_heap_sbs(t.parts[0].src)
    }
}
fn begin_window_rs(t: &mut SiftF1TblRs, sb_lo: u32) -> Result<(), SiftError> {
    let spans: Vec<CSiftWbufSpan> =
        t.wbuf.iter().map(|s| CSiftWbufSpan { vbase: s.vbase, count: s.npages, _pad: 0 }).collect();
    let sb_hi = wbuf_window(&spans, sb_lo, t.range_hi, u64::from(SIFT_SB_PAGES));
    let has_wb = wbuf_has(&spans, sb_lo, u64::from(SIFT_SB_PAGES));
    crate::dml::stor_direct::col_drop_batches(t.parts[0].src, u64::from(sb_lo), u64::from(sb_hi))?;
    let mut kept = Vec::with_capacity(t.wb.len());
    for (sb, cx) in t.wb.drain(..) {
        if sb >= sb_lo && sb < sb_hi {
            kept.push((sb, cx));
        } else {
            // SAFETY: `cx` is a retired write-buffer batch context owned by `t`.
            let _ = unsafe { mcxt_delete(cx) };
        }
    }
    t.wb = kept;
    let fed = t.wb.iter().any(|&(sb, _)| sb == sb_lo);
    if has_wb && !fed {
        let cx = mcxt_create_default(t.cxt_ref())?;
        // SAFETY: the reader keeps its table open, with its state, and `cx` was just created.
        let batch =
            unsafe { wbuf_batch(&*t.rel, crate::dml::core_orch::F1TblRel::from_host(t.st), &mut t.wbuf, sb_lo, &*cx) }?;
        let mut b_arr = [batch];
        let _ = crate::dml::stor_direct::col_add_batches(1, t.parts[0].src, b_arr.as_mut_ptr().cast())?;
        t.wb.push((sb_lo, cx));
    }
    let mut preds = vec![0u8; SIFT_SRCZONE_MAX * SIFT_COL_PRED_SIZE];
    for p in &mut t.parts {
        let np = crate::table::f2::pg::zone_preds(
            (&raw mut *p.zones).cast(),
            t.cxt.cast(),
            p.col.as_mut_ptr().cast(),
            t.absent.as_mut_ptr().cast(),
            t.prune.cast::<SiftSrcPrune>().cast_mut(),
            preds.as_mut_ptr().cast(),
            t.nprune,
        )? as i64;
        crate::dml::stor_direct::begin_filtered_zones(
            np,
            i64::from(p.zones.nzone),
            p.src,
            preds.as_mut_ptr().cast(),
            p.zones.zone.cast(),
            u64::from(sb_lo),
            u64::from(sb_hi),
        )?;
        p.have = crate::dml::stor_direct::col_next(p.src, (&raw mut p.unit).cast())? != 0;
    }
    t.win_hi = sb_hi;
    t.last = -1;
    Ok(())
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_begin(
    impl_ptr: *mut SiftF1TblRs,
    sb_lo: u32,
    sb_hi: u32,
    prune: *const SiftSrcPrune,
    nprune: c_int,
) {
    // SAFETY: caller passes a live `SiftF1TblRs`.
    unsafe {
        let t = &mut *impl_ptr;
        tbl_pg_void(ptr::null_mut(), || {
            t.prune = prune.cast();
            t.nprune = nprune;
            t.range_hi = sb_hi;
            begin_window_rs(t, sb_lo)
        });
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_next(impl_ptr: *mut SiftF1TblRs, unit: *mut SiftSrcUnit) -> bool {
    // SAFETY: caller passes a live `SiftF1TblRs` and writable `SiftSrcUnitC`.
    unsafe {
        let t = &mut *impl_ptr;
        let u = &mut *unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            loop {
                t.sel.compact = false;
                if t.last >= 0 {
                    let lp = &mut t.parts[t.last as usize];
                    lp.have = crate::dml::stor_direct::col_next(lp.src, (&raw mut lp.unit).cast())? != 0;
                }
                let nparts = t.parts.len();
                let mut have = Vec::with_capacity(nparts.max(1));
                let mut sbs = Vec::with_capacity(nparts.max(1));
                for p in &t.parts {
                    have.push(p.have);
                    sbs.push(p.unit.sb);
                }
                let bk = sift_rs_f1_reader_pick_part(&have, &sbs, nparts as c_int);
                if bk < 0 {
                    if t.win_hi < t.range_hi {
                        begin_window_rs(t, t.win_hi)?;
                        continue;
                    }
                    return Ok(false);
                }
                t.last = bk;
                let best = &mut *t.parts[bk as usize];
                let mut nrow = best.unit.nrows;
                if !t.sel.keep.is_null() {
                    let u_a = crate::dml::stor_direct::selection_unit(
                        &mut *(&raw mut t.sel).cast(),
                        &mut *(&raw mut best.unit).cast(),
                    )?;
                    if u_a.found == 0 {
                        continue;
                    }
                    nrow = u_a.rows as u32;
                }
                u.sb = best.unit.sb;
                u.nrow = nrow as c_int;
                u.nsu = best.unit.nsu;
                u.priv_ptr = ptr::from_mut(best).cast();
                return Ok(true);
            }
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_select(impl_ptr: *mut SiftF1TblRs, keep: *const SiftFilter) {
    // SAFETY: caller passes a live `SiftF1TblRs`.
    unsafe { (*impl_ptr).sel.keep = keep.cast() };
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_dict_match(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValue,
    lut: *mut u64,
) -> bool {
    // SAFETY: caller passes a live `SiftSrcUnitC` from `sift_rs_f1_rdr_next`.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(&*unit.cast::<SiftSrcUnitC>(), leaf) else {
                return Ok(false);
            };
            Ok(crate::dml::stor_direct::col_unit_dict_match(
                i64::from(col),
                (&raw mut p.unit).cast(),
                c.cast(),
                lut.cast(),
                u64::from(op as u32),
            )? != 0)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_f1_tbl_filter_text(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValue,
    negate: bool,
    bits: *mut u64,
    left: *mut bool,
) -> bool {
    // SAFETY: caller passes a live `SiftF1TblRs`, `SiftSrcUnitC`, bitmap, and output bool.
    unsafe {
        let t = &*impl_ptr;
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs>();
            let col = p.col[leaf as usize];
            if t.sel.compact || col < 0 {
                return Ok(false);
            }
            let ok = crate::dml::stor_direct::col_unit_filter_inline_text(
                i64::from(col),
                (&raw mut p.unit).cast(),
                c.cast(),
                bits.cast(),
                u64::from(op as u32),
                u64::from(negate),
            )? != 0;
            if ok {
                *left = sift_srcsel_rows_left(bits, u.nrow as u32);
            }
            Ok(ok)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_live(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    bits: *mut u64,
) {
    // SAFETY: caller passes a live `SiftF1TblRs` and `SiftSrcUnitC`.
    unsafe {
        let t = &mut *impl_ptr;
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs>();
            crate::dml::stor_direct::srcsel_live((&raw mut t.sel).cast(), (&raw mut p.unit).cast(), bits.cast())?;
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_vet(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    bits: *mut u64,
) {
    // SAFETY: caller passes a live `SiftF1TblRs` and `SiftSrcUnitC`.
    unsafe {
        let t = &mut *impl_ptr;
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs>();
            crate::dml::stor_direct::srcsel_vet((&raw mut t.sel).cast(), p.src, (&raw mut p.unit).cast(), bits.cast())?;
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_vet_needed(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
) -> bool {
    // SAFETY: caller passes a live `SiftSrcUnitC`.
    unsafe {
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs>();
            Ok(crate::dml::stor_direct::srcsel_vet_needed((&raw mut p.unit).cast())? != 0)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_tids(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    rows: *const u32,
    n: c_int,
    tids: *mut sift_abi::ffi::CItemPointerData,
) {
    // SAFETY: caller passes a live `SiftF1TblRs`, `SiftSrcUnitC`, and `n` rows/tids.
    unsafe {
        let t = &mut *impl_ptr;
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs>();
            let ords = core::ptr::with_exposed_provenance_mut::<u32>(crate::dml::stor_direct::srcsel_ords(
                i64::from(n),
                (&raw mut t.sel).cast(),
                rows.cast(),
            )? as usize);
            let res =
                crate::dml::stor_direct::col_row_tids(i64::from(n), (&raw mut p.unit).cast(), ords.cast(), tids.cast());
            pfree(ords.cast());
            res.map(|_| ())
        });
    }
}
