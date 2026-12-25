//! Pure Rust Format 1 columnar table reader (`sift_f1_tbl_reader`,
//! `sift_f1_tbl_layout`, `sift_f1_tbl_preagg`, `sift_f1_tbl_stats`, `open/next/...`)
//! — zero legacy `OP_F1_READER_IO` / `OP_F1_SRCSEL_IO` / `Q_F1_READER_FIELDS`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, INTERVALOID, INVALID_OID, JSONBOID, NUMERICOID,
    TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;

use crate::am_table_ffi::f1_ktab::sift_ktab_spec;
use crate::f1_tbl_dml_ffi::f1_aux_bulk::{path_stats_rs, wbuf_batch_rs};
use crate::f1_tbl_dml_ffi::f1_c_prims::{
    CSiftColUnitRaw, CSiftColVisibility, CSiftTblScanState, MemoryContextSwitchTo, box_in_mcxt,
    col_off, dir_off, f1_buf, f1_stor_a, f1_stor_b, f1_stor_b2, f1_tup, f1_xact,
    mcxt_create_default, mcxt_delete, ptr_at, rd_at, rel_off, src_off, wr_at,
};
use crate::f1_tbl_dml_ffi::f1_core_gscan_ffi::sift_rs_f1_reader_pick_part;
use crate::f1_tbl_dml_ffi::f1_core_ops::{refresh_rs, wbuf_page_rs};
use crate::f1_tbl_dml_ffi::f1_core_orch::{sift_tbl_vers_build, tbl_rel_impl};
use crate::f1_tbl_dml_ffi::f1_leaf::{
    CSiftTblSeg, SIFT_COL_MAX_COLS, SIFT_SB_PAGES, SIFT_SEG_IMMUTABLE, SIFT_SRC_MAX_RDIMS,
};
use crate::f1_tbl_dml_ffi::f1_reader_io::{rdr_vis_pg_cb, rdr_vis_sb_cb, unit_part_col};
use crate::f1_tbl_dml_ffi::f1_seg_layout::{layout_of_rs, pagg_spec_rs, schema_of_rs};
use crate::f1_tbl_dml_ffi::f1_vac_exec::{auto_defrag_tick_rs, scan_note_rs};
use crate::flip2_f1::reader_preagg::sift_src_preagg_spec;
use crate::flip7_core_root::col_types::sift_col_def_typid;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::{sift_tomb_sync, sift_tomb_sync_at};
use crate::r3_f1_ct_ffi::tbl_scan_reader::{
    CSiftWbufSpan, sift_rs_f1_reader_exact_share, sift_rs_f1_reader_wbuf_has,
    sift_rs_f1_reader_wbuf_window,
};
use crate::r3_f1_ws_ffi::reader::sift_f1_units_pruned;
use crate::r3_f1_ws_ffi::scan::source::ops::sift_col_heap_sbs;
use crate::r3_f1_ws_ffi::src_sel::sift_srcsel_rows_left;
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_OID, pfree, syscat_ptr, tbl_q};
use crate::r3_tbl2_ffi::{
    R3_ERR_INTERNAL, cstr_str, pg_alloc_in, raise_pg_err, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};

const SCL_SCALAR: c_int = 0;
const SCV_I32: c_int = 0;
const SCV_I64: c_int = 1;
const SCV_F64: c_int = 2;
const SCV_CODE: c_int = 3;
const CASHOID: u32 = 790;
const SIFT_COLSRC_MAX_LEAVES: usize = 128;
const SIFT_SRCZONE_MAX: usize = 256;
const SIFT_COL_PRED_SIZE: usize = 32;

#[repr(C)]
struct TblViewHdr {
    nwbuf: c_int,
    _pad: u32,
    dir_len: usize,
}

#[inline]
fn maxalign(x: usize) -> usize {
    (x + 7) & !7
}

#[inline]
fn dir_bytes_rs(dir: *const c_void) -> usize {
    let nsegs = unsafe { rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize };
    dir_off::SEGS + nsegs * size_of::<CSiftSegEntry>()
}

pub(crate) struct TblPartRs {
    pub schema: *const c_void,
    pub src: *mut c_void,
    pub col: Vec<c_int>,
    pub leaf_of_col: Vec<c_int>,
    pub zones: Box<[u8; src_off::ZONES_SIZE]>,
    pub unit: CSiftColUnitRaw,
    pub have: bool,
}

pub(crate) struct SiftF1TblRs {
    pub rel: *mut c_void,
    pub st: *mut c_void,
    pub cxt: *mut c_void,
    pub snapshot: *mut c_void,
    pub dir: *mut c_void,
    pub wbuf: Vec<CSiftTblSeg>,
    pub vers: *mut c_void,
    pub wbuf_lo: u32,
    pub wbuf_hi: u32,
    pub ss: CSiftTblScanState,
    pub lay: *mut c_void,
    pub sel: [u8; src_off::SEL_SIZE],
    pub dict: Vec<[u8; src_off::DICT_SIZE]>,
    pub adict: Vec<[u8; src_off::DICT_SIZE]>,
    pub absent: Vec<[u8; src_off::CONST_SIZE]>,
    pub buf: Vec<[u8; src_off::LBUF_SIZE]>,
    pub raw: Vec<bool>,
    pub wcxt: Vec<*mut c_void>,
    pub wseq: u64,
    pub hcx: *mut c_void,
    pub hdict: [u8; src_off::DICT_SIZE],
    pub rdict: [[u8; src_off::DICT_SIZE]; SIFT_SRC_MAX_RDIMS],
    pub parts: Vec<Box<TblPartRs>>,
    pub wb: Vec<(u32, *mut c_void)>,
    pub prune: *const c_void,
    pub nprune: c_int,
    pub range_hi: u32,
    pub win_hi: u32,
    pub last: c_int,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_tbl_layout(rel: *mut c_void) -> *mut c_void {
    unsafe {
        tbl_pg_ptr(rel, || {
            let st = tbl_rel_impl(rel)?;
            let l = layout_of_rs(rel, st)?;
            let cur = (*l).schema;
            let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
            let natts = f1_tup(20, &[desc], &[], 0, 0)?.u[0] as c_int;
            let lay = pg_alloc_in(ptr::null_mut(), src_off::LAYOUT_SIZE, true)?;
            ptr::write_bytes(lay.cast::<u8>(), 0, src_off::LAYOUT_SIZE);
            wr_at::<u32>(
                lay,
                src_off::LAYOUT_HEAPOId,
                tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32,
            );
            wr_at::<bool>(lay, src_off::LAYOUT_IS_TABLE, true);
            wr_at::<c_int>(lay, src_off::LAYOUT_NATTS, natts);
            let mut attexprs = ptr::null_mut();
            let mut attalias = ptr::null_mut();
            for k in 1..=natts {
                let va = f1_tup(48, &[rel], &[], i64::from(k), 0)?;
                attexprs = syscat_ptr(26, &[attexprs, va.p[1]], &[], 0)?;
                attalias = syscat_ptr(26, &[attalias, va.p[2]], &[], 0)?;
            }
            wr_at(lay, src_off::LAYOUT_ATTEXPRS, attexprs);
            wr_at(lay, src_off::LAYOUT_ATTALIAS, attalias);
            let nleaves = (rd_at::<c_int>(cur, col_off::SCHEMA_NCOLS) - 1).max(0) as usize;
            wr_at::<c_int>(lay, src_off::LAYOUT_NLEAVES, nleaves as c_int);
            let leaves = pg_alloc_in(ptr::null_mut(), nleaves.max(1) * src_off::LEAF_SIZE, true)?;
            ptr::write_bytes(leaves.cast::<u8>(), 0, nleaves.max(1) * src_off::LEAF_SIZE);
            wr_at(lay, src_off::LAYOUT_LEAF, leaves);
            let cols: *const u8 = rd_at(cur, col_off::SCHEMA_COLS);
            for i in 0..nleaves {
                let def = cols.add(i * col_off::DEF_SIZE);
                let lf = leaves
                    .cast::<u8>()
                    .add(i * src_off::LEAF_SIZE)
                    .cast::<c_void>();
                let attno: i16 = rd_at(def.cast(), col_off::DEF_ATTNO);
                let path: *const c_char = rd_at(def.cast(), col_off::DEF_PATH);
                if attno > 0 && !path.is_null() && *path != 0 {
                    let _ = f1_stor_b(64, &[cols.cast_mut().cast(), desc, lf], &[], i as i64)?;
                    continue;
                }
                let typid = sift_col_def_typid(desc, def.cast());
                let store: u8 = rd_at(def.cast(), col_off::DEF_STORE);
                let dtype: u8 = rd_at(def.cast(), col_off::DEF_TYPE);
                let scale: u8 = rd_at(def.cast(), col_off::DEF_SCALE);
                let is_wide_t = f1_tup(48, &[], &[u64::from(typid)], 0, 1)?.u[0] != 0;
                let wide = is_wide_t && store != SIFT_COLS_INT;
                let att_info = f1_tup(13, &[desc], &[], i64::from(attno), 0)?;
                let attlen = att_info.u[3] as i64;
                let vt = match store {
                    SIFT_COLS_INT => {
                        if dtype == SIFT_COLT_NUMERIC || attlen == 8 {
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
                    || (typid == NUMERICOID && store == SIFT_COLS_VAR)
                {
                    typid
                } else {
                    INVALID_OID
                };
                wr_at::<c_int>(lf, src_off::LEAF_ID, i as c_int);
                wr_at::<c_int>(lf, src_off::LEAF_ATTNO, c_int::from(attno));
                wr_at::<c_int>(lf, src_off::LEAF_PARENT, -1);
                wr_at::<c_int>(lf, src_off::LEAF_KIND, SCL_SCALAR);
                wr_at::<c_int>(lf, src_off::LEAF_VTYPE, if wide { SCV_CODE } else { vt });
                wr_at::<u32>(lf, src_off::LEAF_TYPID, typid);
                wr_at::<bool>(lf, src_off::LEAF_WIDE, wide);
                wr_at::<u32>(lf, src_off::LEAF_WTYPID, wtypid);
                wr_at::<c_int>(lf, src_off::LEAF_SCALE, c_int::from(scale));
                wr_at::<bool>(lf, src_off::LEAF_LOSSY, !wide && store == SIFT_COLS_VAR);
                if typid == JSONBOID {
                    let anm = cstr_str(att_info.p[0].cast());
                    let cp = CString::new(format!("{anm}#present")).unwrap_or_default();
                    let buf = pg_alloc_in(ptr::null_mut(), cp.as_bytes_with_nul().len(), false)?
                        .cast::<u8>();
                    ptr::copy_nonoverlapping(
                        cp.as_ptr().cast::<u8>(),
                        buf,
                        cp.as_bytes_with_nul().len(),
                    );
                    wr_at(lf, src_off::LEAF_COLPATH, buf);
                    let nm = b"#present\0";
                    ptr::copy_nonoverlapping(
                        nm.as_ptr(),
                        lf.cast::<u8>().add(src_off::LEAF_NAME),
                        nm.len(),
                    );
                }
            }
            Ok(lay)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_open(
    heap: *mut c_void,
    _index: *mut c_void,
    snapshot: *mut c_void,
    mcxt: *mut c_void,
    view: *const c_void,
) -> *mut c_void {
    unsafe {
        tbl_pg_ptr(heap, || {
            let st = tbl_rel_impl(heap)?;
            auto_defrag_tick_rs(heap, st)?;
            refresh_rs(heap, st)?;
            scan_note_rs(heap, st)?;
            let old = MemoryContextSwitchTo(mcxt);
            let open_res: Result<*mut c_void, SiftError> = (|| {
                let reg_snap = f1_xact(18, &[snapshot], &[], 0)?.u[0] as usize as *mut c_void;
                let relid = tbl_q(Q_REL_OID, heap, ptr::null(), 0);
                let mut sel = [0u8; src_off::SEL_SIZE];
                let _ = f1_stor_b(66, &[sel.as_mut_ptr().cast(), mcxt], &[relid], 0)?;
                let _ = f1_xact(44, &[heap], &[], 0)?;
                let tomb_ptr = ptr_at(st, rel_off::TOMB);
                let (dir, mut wbuf): (*mut c_void, Vec<CSiftTblSeg>) = if !view.is_null() {
                    let vh = &*view.cast::<TblViewHdr>();
                    let d = pg_alloc_in(mcxt.cast(), vh.dir_len, false)?;
                    ptr::copy_nonoverlapping(
                        view.cast::<u8>().add(size_of::<TblViewHdr>()),
                        d.cast::<u8>(),
                        vh.dir_len,
                    );
                    let nw = vh.nwbuf.max(0) as usize;
                    let mut wb = vec![CSiftTblSeg::default(); nw];
                    if nw > 0 {
                        let off = maxalign(size_of::<TblViewHdr>() + vh.dir_len);
                        ptr::copy_nonoverlapping(
                            view.cast::<u8>().add(off).cast::<CSiftTblSeg>(),
                            wb.as_mut_ptr(),
                            nw,
                        );
                    }
                    sift_tomb_sync_at(heap, tomb_ptr.cast(), d.cast());
                    (d, wb)
                } else {
                    sift_tomb_sync(heap, tomb_ptr.cast());
                    let st_dir: *mut c_void = rd_at(st, rel_off::DIR);
                    let d = f1_stor_a(1, &[st_dir], &[], 0)?.u[0] as usize as *mut c_void;
                    let nw = rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize;
                    let swb: *const CSiftTblSeg = rd_at(st, rel_off::WBUF);
                    let mut wb = vec![CSiftTblSeg::default(); nw];
                    if nw > 0 {
                        ptr::copy_nonoverlapping(swb, wb.as_mut_ptr(), nw);
                    }
                    for s in &mut wb {
                        let _ = f1_stor_a(19, &[heap, (s as *mut CSiftTblSeg).cast()], &[], 0)?;
                    }
                    (d, wb)
                };
                let vers = sift_tbl_vers_build(heap, st, dir, mcxt);
                let mut wbuf_lo = u32::MAX;
                let mut wbuf_hi = 0u32;
                for s in &wbuf {
                    if s.npages > 0 {
                        wbuf_lo = wbuf_lo.min((s.vbase / u64::from(SIFT_SB_PAGES)) as u32);
                        wbuf_hi = wbuf_hi.max(
                            ((s.vbase + u64::from(s.npages) - 1) / u64::from(SIFT_SB_PAGES)) as u32,
                        );
                    }
                }
                let lay = sift_f1_tbl_layout(heap);
                let nl = rd_at::<c_int>(lay, src_off::LAYOUT_NLEAVES).max(0) as usize;
                let leaves: *const u8 = rd_at(lay, src_off::LAYOUT_LEAF);
                let desc = f1_tup(19, &[heap], &[], 0, 0)?.u[0] as usize as *mut c_void;
                let mut absent = vec![[0u8; src_off::CONST_SIZE]; nl.max(1)];
                for i in 0..nl {
                    let lf = leaves.add(i * src_off::LEAF_SIZE).cast::<c_void>();
                    let path: *const c_void = rd_at(lf, src_off::LEAF_PATH);
                    let parent: c_int = rd_at(lf, src_off::LEAF_PARENT);
                    if !path.is_null() || parent >= 0 {
                        wr_at::<bool>(absent[i].as_mut_ptr().cast(), src_off::CONST_UNKNOWN, true);
                        continue;
                    }
                    let attno: c_int = rd_at(lf, src_off::LEAF_ATTNO);
                    let ma = f1_tup(10, &[desc], &[], i64::from(attno), 0)?;
                    let isnull = ma.u[1] != 0;
                    wr_at::<bool>(absent[i].as_mut_ptr().cast(), src_off::CONST_ISNULL, isnull);
                    let nm = cstr_str(lf.cast::<u8>().add(src_off::LEAF_NAME).cast());
                    let wide: bool = rd_at(lf, src_off::LEAF_WIDE);
                    let vtype: c_int = rd_at(lf, src_off::LEAF_VTYPE);
                    let typid: u32 = rd_at(lf, src_off::LEAF_TYPID);
                    if nm == "#present" {
                        wr_at::<i64>(
                            absent[i].as_mut_ptr().cast(),
                            src_off::CONST_V,
                            i64::from(!isnull),
                        );
                    } else if !isnull && !wide && (vtype == SCV_I32 || vtype == SCV_I64) {
                        let d = ma.u[0];
                        let val: i64 = match typid {
                            INT2OID => (d as i16) as i64,
                            INT4OID | DATEOID => (d as i32) as i64,
                            BOOLOID => i64::from((d & 0xFF) != 0),
                            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | TIMEOID | CASHOID => d as i64,
                            NUMERICOID => {
                                let sc: c_int = rd_at(lf, src_off::LEAF_SCALE);
                                f1_tup(48, &[], &[d], i64::from(sc), 2)?.u[0] as i64
                            }
                            _ => (d as u32 as i32) as i64,
                        };
                        wr_at::<i64>(absent[i].as_mut_ptr().cast(), src_off::CONST_V, val);
                    }
                }
                let nwbuf_c = wbuf.len() as c_int;
                let wbuf_ptr = if wbuf.is_empty() {
                    ptr::null_mut()
                } else {
                    wbuf.as_mut_ptr().cast()
                };
                let t_ptr = box_in_mcxt(
                    mcxt,
                    SiftF1TblRs {
                        rel: heap,
                        st,
                        cxt: mcxt,
                        snapshot: reg_snap,
                        dir,
                        wbuf,
                        vers,
                        wbuf_lo,
                        wbuf_hi,
                        ss: CSiftTblScanState {
                            st,
                            wbuf: wbuf_ptr,
                            nwbuf: nwbuf_c,
                            _pad: 0,
                            vers,
                            snapshot: reg_snap,
                        },
                        lay,
                        sel,
                        dict: vec![[0u8; src_off::DICT_SIZE]; nl],
                        adict: vec![[0u8; src_off::DICT_SIZE]; nl],
                        absent,
                        buf: vec![[0u8; src_off::LBUF_SIZE]; nl],
                        raw: vec![false; nl],
                        wcxt: vec![ptr::null_mut(); nl],
                        wseq: 0,
                        hcx: ptr::null_mut(),
                        hdict: [0u8; src_off::DICT_SIZE],
                        rdict: [[0u8; src_off::DICT_SIZE]; SIFT_SRC_MAX_RDIMS],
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
                t.ss.wbuf = if t.wbuf.is_empty() {
                    ptr::null_mut()
                } else {
                    t.wbuf.as_mut_ptr().cast()
                };
                let mut vis = CSiftColVisibility {
                    sb: rdr_vis_sb_cb,
                    page: rdr_vis_pg_cb,
                    rows: ptr::null(),
                    arg: t_ptr.cast(),
                    stream: ptr::null(),
                };
                let next_vb: u64 = rd_at(dir, dir_off::META_NEXT_VB);
                let sbs = (next_vb / u64::from(SIFT_SB_PAGES) + 1) as u32;
                let cur = (*layout_of_rs(heap, st)?).schema;
                let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
                let dir_segs: *const CSiftSegEntry = ptr_at(dir, dir_off::SEGS).cast();
                let mut layouts: Vec<*const c_void> = vec![ptr::null(); nsegs.max(1)];
                for i in 0..nsegs {
                    if (*dir_segs.add(i)).kind == SIFT_SEG_IMMUTABLE {
                        layouts[i] = schema_of_rs(heap, st, dir, i)?;
                    }
                }
                let cur_cols: *const u8 = rd_at(cur, col_off::SCHEMA_COLS);
                for pass in -1isize..(nsegs as isize) {
                    let sc = if pass < 0 {
                        cur.cast_const()
                    } else {
                        layouts[pass as usize]
                    };
                    if sc.is_null() {
                        continue;
                    }
                    let sc_hash: u64 = rd_at(sc, col_off::SCHEMA_HASH);
                    if t.parts
                        .iter()
                        .any(|p| rd_at::<u64>(p.schema, col_off::SCHEMA_HASH) == sc_hash)
                    {
                        continue;
                    }
                    let src = f1_stor_b(
                        15,
                        &[
                            heap,
                            sc.cast_mut(),
                            dir,
                            layouts.as_mut_ptr().cast(),
                            (&raw mut vis).cast(),
                            mcxt,
                        ],
                        &[u64::from(sbs)],
                        0,
                    )?
                    .u[0] as usize as *mut c_void;
                    let sc_nc = rd_at::<c_int>(sc, col_off::SCHEMA_NCOLS).max(0) as usize;
                    let sc_cols: *const u8 = rd_at(sc, col_off::SCHEMA_COLS);
                    let mut col = vec![-1i32; nl];
                    let mut leaf_of_col = vec![-1i32; sc_nc];
                    for i in 0..nl {
                        let want = cur_cols.add(i * col_off::DEF_SIZE);
                        let w_att: i16 = rd_at(want.cast(), col_off::DEF_ATTNO);
                        let w_path_p: *const c_char = rd_at(want.cast(), col_off::DEF_PATH);
                        let w_path = if w_path_p.is_null() {
                            ""
                        } else {
                            cstr_str(w_path_p)
                        };
                        let w_kind: u8 = rd_at(want.cast(), col_off::DEF_KIND);
                        let w_store: u8 = rd_at(want.cast(), col_off::DEF_STORE);
                        let w_type: u8 = rd_at(want.cast(), col_off::DEF_TYPE);
                        let mut found = -1i32;
                        for j in 0..sc_nc {
                            let have = sc_cols.add(j * col_off::DEF_SIZE);
                            let h_att: i16 = rd_at(have.cast(), col_off::DEF_ATTNO);
                            let h_path_p: *const c_char = rd_at(have.cast(), col_off::DEF_PATH);
                            let h_path = if h_path_p.is_null() {
                                ""
                            } else {
                                cstr_str(h_path_p)
                            };
                            if h_att != w_att || h_path != w_path {
                                continue;
                            }
                            let h_store: u8 = rd_at(have.cast(), col_off::DEF_STORE);
                            if w_att > 0 && !w_path.is_empty() {
                                let h_kind: u8 = rd_at(have.cast(), col_off::DEF_KIND);
                                let h_type: u8 = rd_at(have.cast(), col_off::DEF_TYPE);
                                if h_kind == w_kind && h_store == w_store && h_type == w_type {
                                    found = j as i32;
                                    break;
                                }
                                continue;
                            }
                            if h_store != w_store
                                && !(h_store == SIFT_COLS_VAR && w_store == SIFT_COLS_STR)
                            {
                                return Err(raise_pg_err(
                                    R3_ERR_INTERNAL,
                                    &format!(
                                        "sift_table: a segment holds column {w_att} in another storage than the table's"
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
                        zones: Box::new([0u8; src_off::ZONES_SIZE]),
                        unit: CSiftColUnitRaw::default(),
                        have: false,
                    }));
                }
                Ok(t_ptr.cast())
            })();
            MemoryContextSwitchTo(old);
            #[cfg(feature = "testing")]
            if open_res.is_ok() {
                let _ = f1_xact(29, &[], &[], 0)?;
            }
            open_res
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_view_size(impl_ptr: *mut c_void) -> usize {
    let t = unsafe { &*impl_ptr.cast::<SiftF1TblRs>() };
    maxalign(size_of::<TblViewHdr>() + dir_bytes_rs(t.dir))
        + t.wbuf.len() * size_of::<CSiftTblSeg>()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_view_export(impl_ptr: *mut c_void, buf: *mut c_void) {
    let t = unsafe { &*impl_ptr.cast::<SiftF1TblRs>() };
    let dlen = dir_bytes_rs(t.dir);
    unsafe {
        let vh = &mut *buf.cast::<TblViewHdr>();
        vh.nwbuf = t.wbuf.len() as c_int;
        vh.dir_len = dlen;
        ptr::copy_nonoverlapping(
            t.dir.cast::<u8>(),
            buf.cast::<u8>().add(size_of::<TblViewHdr>()),
            dlen,
        );
        if !t.wbuf.is_empty() {
            let off = maxalign(size_of::<TblViewHdr>() + dlen);
            ptr::copy_nonoverlapping(
                t.wbuf.as_ptr(),
                buf.cast::<u8>().add(off).cast::<CSiftTblSeg>(),
                t.wbuf.len(),
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_close(impl_ptr: *mut c_void) {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            for p in &t.parts {
                let _ = f1_stor_b(16, &[p.src], &[], 0)?;
            }
            let _ = f1_xact(19, &[t.snapshot], &[], 0)?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_pruned(impl_ptr: *mut c_void, out: *mut c_void) {
    let t = unsafe { &*impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        for p in &t.parts {
            sift_f1_units_pruned(p.src, out.cast());
        }
        let skipped: u64 = rd_at(t.sel.as_ptr().cast(), src_off::SEL_SKIPPED);
        let cur: u64 = rd_at(out, 8);
        wr_at(out, 8, cur + skipped);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_source_layout(impl_ptr: *const c_void) -> *const c_void {
    unsafe { (*impl_ptr.cast::<SiftF1TblRs>()).lay }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_nsb(impl_ptr: *mut c_void) -> u32 {
    let t = unsafe { &*impl_ptr.cast::<SiftF1TblRs>() };
    if t.parts.is_empty() {
        return 0;
    }
    unsafe { sift_col_heap_sbs(t.parts[0].src) }
}

fn begin_window_rs(t: &mut SiftF1TblRs, sb_lo: u32) -> Result<(), SiftError> {
    let spans: Vec<CSiftWbufSpan> = t
        .wbuf
        .iter()
        .map(|s| CSiftWbufSpan {
            vbase: s.vbase,
            count: s.npages,
            _pad: 0,
        })
        .collect();
    let sp_ptr = if spans.is_empty() {
        ptr::null()
    } else {
        spans.as_ptr()
    };
    let sb_hi = unsafe {
        sift_rs_f1_reader_wbuf_window(
            sp_ptr,
            spans.len() as c_int,
            sb_lo,
            t.range_hi,
            u64::from(SIFT_SB_PAGES),
        )
    };
    let has_wb = unsafe {
        sift_rs_f1_reader_wbuf_has(
            sp_ptr,
            spans.len() as c_int,
            sb_lo,
            u64::from(SIFT_SB_PAGES),
        )
    };
    let _ = f1_stor_b(
        67,
        &[t.parts[0].src],
        &[u64::from(sb_lo), u64::from(sb_hi)],
        0,
    )?;
    let mut kept = Vec::with_capacity(t.wb.len());
    for (sb, cx) in t.wb.drain(..) {
        if sb >= sb_lo && sb < sb_hi {
            kept.push((sb, cx));
        } else {
            let _ = mcxt_delete(cx);
        }
    }
    t.wb = kept;
    let fed = t.wb.iter().any(|&(sb, _)| sb == sb_lo);
    if has_wb && !fed {
        let cx = mcxt_create_default(t.cxt)?;
        let wb_ptr = if t.wbuf.is_empty() {
            ptr::null_mut()
        } else {
            t.wbuf.as_mut_ptr()
        };
        let batch = wbuf_batch_rs(t.rel, t.st, wb_ptr, t.wbuf.len() as c_int, sb_lo, cx)?;
        let mut b_arr = [batch];
        let _ = f1_stor_b(29, &[t.parts[0].src, b_arr.as_mut_ptr().cast()], &[], 1)?;
        t.wb.push((sb_lo, cx));
    }
    let mut preds = vec![0u8; SIFT_SRCZONE_MAX * SIFT_COL_PRED_SIZE];
    for p in &mut t.parts {
        let np = f1_stor_b(
            68,
            &[
                p.zones.as_mut_ptr().cast(),
                t.cxt,
                p.col.as_mut_ptr().cast(),
                t.absent.as_mut_ptr().cast(),
                t.prune.cast_mut(),
                preds.as_mut_ptr().cast(),
            ],
            &[],
            i64::from(t.nprune),
        )?
        .u[0] as i64;
        let z_ptr: *mut c_void = unsafe { rd_at(p.zones.as_ptr().cast(), 8) };
        let nz: c_int = unsafe { rd_at(p.zones.as_ptr().cast(), 16) };
        let _ = f1_stor_b2(
            28,
            &[p.src, preds.as_mut_ptr().cast(), z_ptr],
            &[u64::from(sb_lo), u64::from(sb_hi)],
            np,
            i64::from(nz),
        )?;
        p.have = f1_stor_b(18, &[p.src, (&raw mut p.unit).cast()], &[], 0)?.u[0] != 0;
    }
    t.win_hi = sb_hi;
    t.last = -1;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_begin(
    impl_ptr: *mut c_void,
    sb_lo: u32,
    sb_hi: u32,
    prune: *const c_void,
    nprune: c_int,
) {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            t.prune = prune;
            t.nprune = nprune;
            t.range_hi = sb_hi;
            begin_window_rs(t, sb_lo)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_next(impl_ptr: *mut c_void, unit: *mut c_void) -> bool {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            loop {
                wr_at::<bool>(t.sel.as_mut_ptr().cast(), src_off::SEL_COMPACT, false);
                if t.last >= 0 {
                    let lp = &mut t.parts[t.last as usize];
                    lp.have =
                        f1_stor_b(18, &[lp.src, (&raw mut lp.unit).cast()], &[], 0)?.u[0] != 0;
                }
                let nparts = t.parts.len();
                let mut have = Vec::with_capacity(nparts.max(1));
                let mut sbs = Vec::with_capacity(nparts.max(1));
                for p in &t.parts {
                    have.push(p.have);
                    sbs.push(p.unit.sb);
                }
                let bk = sift_rs_f1_reader_pick_part(have.as_ptr(), sbs.as_ptr(), nparts as c_int);
                if bk < 0 {
                    if t.win_hi < t.range_hi {
                        begin_window_rs(t, t.win_hi)?;
                        continue;
                    }
                    return Ok(false);
                }
                t.last = bk;
                let best: *mut TblPartRs = &mut *t.parts[bk as usize];
                let mut nrow = (*best).unit.nrows;
                let keep: *const c_void = rd_at(t.sel.as_ptr().cast(), src_off::SEL_KEEP);
                if !keep.is_null() {
                    let u_a = f1_stor_b(
                        69,
                        &[t.sel.as_mut_ptr().cast(), (&raw mut (*best).unit).cast()],
                        &[],
                        0,
                    )?;
                    if u_a.u[0] == 0 {
                        continue;
                    }
                    nrow = u_a.u[1] as u32;
                }
                wr_at::<u32>(unit, src_off::UNIT_SB, (*best).unit.sb);
                wr_at::<u32>(unit, src_off::UNIT_NROW, nrow);
                wr_at::<u32>(unit, src_off::UNIT_NSU, (*best).unit.nsu);
                wr_at::<*mut c_void>(unit, src_off::UNIT_PRIV, best.cast());
                return Ok(true);
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_select(impl_ptr: *mut c_void, keep: *const c_void) {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe { wr_at(t.sel.as_mut_ptr().cast(), src_off::SEL_KEEP, keep) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_tbl_dict_match(
    _impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    op: c_int,
    c: *const c_void,
    lut: *mut u64,
) -> bool {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(unit, leaf) else {
                return Ok(false);
            };
            Ok(f1_stor_b(
                26,
                &[(&raw mut p.unit).cast(), c.cast_mut(), lut.cast()],
                &[u64::from(op as u32)],
                i64::from(col),
            )?
            .u[0]
                != 0)
        })
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f1_tbl_filter_text(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    op: c_int,
    c: *const c_void,
    negate: bool,
    bits: *mut u64,
    left: *mut bool,
) -> bool {
    let t = unsafe { &*impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let compact: bool = rd_at(t.sel.as_ptr().cast(), src_off::SEL_COMPACT);
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let col = p.col[leaf as usize];
            if compact || col < 0 {
                return Ok(false);
            }
            let ok = f1_stor_b(
                27,
                &[(&raw mut p.unit).cast(), c.cast_mut(), bits.cast()],
                &[u64::from(op as u32), u64::from(negate)],
                i64::from(col),
            )?
            .u[0]
                != 0;
            if ok {
                let nrow: u32 = rd_at(unit, src_off::UNIT_NROW);
                *left = sift_srcsel_rows_left(bits, nrow);
            }
            Ok(ok)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_live(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    bits: *mut u64,
) {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let _ = f1_stor_b(
                32,
                &[
                    t.sel.as_mut_ptr().cast(),
                    (&raw mut p.unit).cast(),
                    bits.cast(),
                ],
                &[],
                0,
            )?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_vet(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    bits: *mut u64,
) {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let _ = f1_stor_b(
                33,
                &[
                    t.sel.as_mut_ptr().cast(),
                    p.src,
                    (&raw mut p.unit).cast(),
                    bits.cast(),
                ],
                &[],
                0,
            )?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_vet_needed(
    _impl_ptr: *mut c_void,
    unit: *const c_void,
) -> bool {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            Ok(f1_stor_b(74, &[(&raw mut p.unit).cast()], &[], 0)?.u[0] != 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_tids(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    rows: *const u32,
    n: c_int,
    tids: *mut c_void,
) {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let ords = f1_stor_b(
                72,
                &[t.sel.as_mut_ptr().cast(), rows.cast_mut().cast()],
                &[],
                i64::from(n),
            )?
            .u[0] as usize as *mut c_void;
            let res = f1_stor_b(
                30,
                &[(&raw mut p.unit).cast(), ords, tids],
                &[],
                i64::from(n),
            );
            pfree(ords);
            res.map(|_| ())
        });
    }
}
