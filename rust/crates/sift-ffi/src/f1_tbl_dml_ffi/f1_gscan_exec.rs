//! Pure Rust Format 1 group scan (`GscanState`), fetch-scan cache (`fcache`),
//! and `group_locate` / `group_fetch` (completely replacing `table_f1_gscan_pg.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::f1_tbl_dml_ffi::f1_c_prims::{
    CSiftColSelRaw, CSiftColUnitRaw, CSiftColVecRaw, CSiftColVerSum, CSiftColVisibility,
    CSiftTblScanState, MemoryContextSwitchTo, box_in_mcxt, col_off, dir_off, f1_stor_a, f1_stor_b,
    f1_tup, f1_xact, mcxt_create_small, mcxt_delete, mcxt_reset, ptr_at, rd_at, rel_off,
    sift_col_bit_test, sift_dir_version, sift_key_from_tid, wr_at,
};
use crate::f1_tbl_dml_ffi::f1_core_gscan_ffi::{
    sift_rs_f1_gscan_src_map, sift_rs_f1_gscan_win_bounds,
};
use crate::f1_tbl_dml_ffi::f1_core_orch::{sift_tbl_vers_build, sift_tbl_vers_sb};
use crate::f1_tbl_dml_ffi::f1_gcache_ffi::{
    sift_rs_f1_gcache_schema_by_gen, sift_rs_f1_gcache_schema_by_hash, sift_rs_f1_gcache_schema_put,
};
use crate::f1_tbl_dml_ffi::f1_leaf::{
    Q_F1_DIR_FIELDS, SIFT_COL_IDXPAD, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEG_IMMUTABLE,
    tid_key,
};
use crate::f1_tbl_dml_ffi::f1_promote_gscan_ffi::{
    sift_rs_f1_gnav_free, sift_rs_f1_gnav_last_idx, sift_rs_f1_gnav_new, sift_rs_f1_gnav_range,
};
use crate::f1_tbl_dml_ffi::f1_scan_exec::sift_tbl_filter_page_vers;
use crate::f1_tbl_dml_ffi::f1_scan_ffi::CSiftTblBlockRow;
use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_any;
use crate::r3_f1_ct_ffi::tbl_mvcc::{CSiftTblRowVer, sift_tbl_ver_state};
use crate::r3_f1_ct_ffi::tbl_scan_reader::{
    CItemPointer, sift_rs_f1_gscan_block_start, sift_rs_f1_gscan_exc_find,
    sift_rs_f1_gscan_win_rows,
};
use crate::r3_f1_ws_ffi::scan::read::ops::sift_col_unit_ref;
use crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_idx;
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_OID, tbl_q};
use crate::r3_tbl2_ffi::{R3_ERR_SERIALIZATION_FAILURE, raise_pg_err};

const SB_KEYS: u64 = (SIFT_SB_PAGES as u64) << 16;
const SIFT_TBL_VER_ALL: c_int = 0;
const SIFT_TBL_VER_NONE: c_int = 1;
const SIFT_BUDGET_WORK_MEM: c_int = 0;

#[repr(C)]
struct VisArg {
    rel: *mut c_void,
    ss: CSiftTblScanState,
}

pub(crate) struct GroupSrc {
    pub(crate) src: *mut c_void,
    pub(crate) schema: *const c_void,
    pub(crate) leaf: Vec<c_int>,
    pub(crate) exc: c_int,
}

pub(crate) struct UnitTids {
    pub(crate) src: usize,
    pub(crate) ordinal: u32,
    pub(crate) n: u32,
    pub(crate) tid: Vec<CItemPointerData>,
    pub(crate) ord: Vec<u32>,
    pub(crate) ix: *mut c_void,
    pub(crate) live: Vec<u64>,
    pub(crate) xmin: Vec<u32>,
    pub(crate) cmin: Vec<u32>,
}

pub(crate) struct GscanState {
    pub(crate) rel: *mut c_void,
    pub(crate) st: *mut c_void,
    pub(crate) desc: *mut c_void,
    pub(crate) snapshot: *mut c_void,
    pub(crate) cxt: *mut c_void,
    pub(crate) rowcxt: *mut c_void,
    pub(crate) unitcxt: *mut c_void,
    pub(crate) wincxt: *mut c_void,
    pub(crate) nav: *mut c_void,
    _vis_arg: Box<VisArg>,
    pub(crate) sources: Vec<GroupSrc>,
    pub(crate) cur: usize,
    pub(crate) unit: CSiftColUnitRaw,
    pub(crate) vec: Vec<CSiftColVecRaw>,
    pub(crate) vwin: Vec<bool>,
    pub(crate) token: u32,
    pub(crate) win_token: u32,
    pub(crate) win_lo: u32,
    pub(crate) win_n: u32,
    pub(crate) win_rows: u32,
    pub(crate) natts: usize,
    pub(crate) values: Vec<u64>,
    isnull: Vec<bool>,
    pub(crate) cu: Vec<UnitTids>,
    cache_sb: u32,
    serial: u64,
    rd_unit: c_int,
    rd_serial: u64,
    point: bool,
    pub(crate) refs: u32,
    ended: bool,
    pub(crate) cached: bool,
    plain: bool,
    hidden: bool,
    want: *mut c_void,
    tids: Vec<CItemPointerData>,
    ord: Vec<u32>,
    useg: *mut c_void,
    uu: u32,
    usum: CSiftColVerSum,
    xm: Vec<u32>,
    cm: Vec<u32>,
}

impl Drop for GscanState {
    fn drop(&mut self) {
        if !self.nav.is_null() {
            // SAFETY: frees Rust group navigator owned by this `GscanState`.
            unsafe { sift_rs_f1_gnav_free(self.nav) };
            self.nav = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn gscan_vis_sb(arg: *mut c_void, sb: u32, pm: *mut u64) {
    // SAFETY: `arg` points to live `VisArg` inside `GscanState`.
    unsafe {
        let v = &*arg.cast::<VisArg>();
        let tomb = ptr_at(v.ss.st, rel_off::TOMB);
        let pl = !sift_tomb_any(
            tomb.cast(),
            u64::from(sb) * SB_KEYS,
            u64::from(sb + 1) * SB_KEYS - 1,
        ) && sift_tbl_vers_sb(v.rel, v.ss.snapshot, v.ss.vers, sb) == SIFT_TBL_VER_ALL;
        ptr::write_bytes(pm, if pl { 0xFF } else { 0 }, SIFT_PAGEMASK_WORDS);
    }
}

unsafe extern "C" fn gscan_vis_pg(arg: *mut c_void, blk: u32, om: *mut u64) -> c_int {
    // SAFETY: `arg` points to live `VisArg` inside `GscanState`.
    unsafe {
        let v = &*arg.cast::<VisArg>();
        sift_tbl_filter_page_vers(v.rel, (&raw const v.ss).cast(), blk, om, false)
    }
}

fn ensure_window_rs(g: &mut GscanState, pos: u32, col: usize) -> Result<u32, SiftError> {
    let windowed = if g.vec[col].n == u32::MAX {
        f1_stor_b(
            23,
            &[(&raw const g.unit).cast_mut().cast()],
            &[],
            col as i64,
        )?
        .u[0]
            != 0
    } else {
        g.vwin[col]
    };
    if windowed && (g.win_token != g.token || pos.wrapping_sub(g.win_lo) >= g.win_n) {
        mcxt_reset(g.wincxt)?;
        let ncols: c_int = unsafe { rd_at(g.sources[g.cur].schema, col_off::SCHEMA_NCOLS) };
        for c in 0..(ncols.max(0) as usize) {
            if g.vwin[c] {
                g.vec[c].n = u32::MAX;
                g.vwin[c] = false;
            }
        }
        let unit_nrows: u32 = unsafe { rd_at((&raw const g.unit).cast(), col_off::UNIT_NROWS) };
        unsafe {
            sift_rs_f1_gscan_win_bounds(pos, g.win_rows, unit_nrows, &mut g.win_lo, &mut g.win_n)
        };
        g.win_token = g.token;
    }
    if g.vec[col].n == u32::MAX {
        let mut rd = CSiftColVecRaw::default();
        if windowed {
            let _ = f1_stor_b(
                25,
                &[
                    (&raw const g.unit).cast_mut().cast(),
                    (&raw mut rd).cast(),
                    g.wincxt,
                ],
                &[u64::from(g.win_lo), u64::from(g.win_n)],
                col as i64,
            )?;
        } else {
            let old = unsafe { MemoryContextSwitchTo(g.unitcxt) };
            let r = f1_stor_b(
                24,
                &[
                    (&raw const g.unit).cast_mut().cast(),
                    ptr::null_mut(),
                    (&raw mut rd).cast(),
                ],
                &[],
                col as i64,
            );
            unsafe { MemoryContextSwitchTo(old) };
            r?;
        }
        g.vec[col] = rd;
        g.vwin[col] = windowed;
    }
    Ok(if windowed { pos - g.win_lo } else { pos })
}

fn fill_attr_rs(g: &mut GscanState, pos: u32, a: usize) -> Result<(u64, bool), SiftError> {
    let ai = f1_tup(13, &[g.desc], &[], a as i64, 0)?;
    if ai.u[1] != 0 {
        return Ok((0, true));
    }
    let leaf = g.sources[g.cur].leaf[a];
    if leaf < 0 {
        let m = f1_tup(10, &[g.desc], &[], a as i64, 0)?;
        return Ok((m.u[0], m.u[1] != 0));
    }
    let leaf_u = leaf as usize;
    let at = ensure_window_rs(g, pos, leaf_u)?;
    // SAFETY: reads `nulls` and `ovf` bitmap pointers from `CSiftColVecRaw`.
    let nulls: *const u64 = unsafe { rd_at((&raw const g.vec[leaf_u]).cast(), col_off::VEC_NULLS) };
    if !nulls.is_null() && unsafe { sift_col_bit_test(nulls, at) } {
        let ovf: *const u64 = unsafe { rd_at((&raw const g.vec[leaf_u]).cast(), col_off::VEC_OVF) };
        if !ovf.is_null() && unsafe { sift_col_bit_test(ovf, at) } {
            let exc = g.sources[g.cur].exc as usize;
            let eat = ensure_window_rs(g, pos, exc)? as usize;
            let vbytes: *const u8 =
                unsafe { rd_at((&raw const g.vec[exc]).cast(), col_off::VEC_VBYTES) };
            let voff: *const u64 =
                unsafe { rd_at((&raw const g.vec[exc]).cast(), col_off::VEC_VOFF) };
            let (off0, off1) = unsafe { (*voff.add(eat), *voff.add(eat + 1)) };
            let (mut ep, mut elen) = (ptr::null::<u8>(), 0u32);
            let found = unsafe {
                sift_rs_f1_gscan_exc_find(
                    vbytes.add(off0 as usize),
                    (off1 - off0) as u32,
                    a as c_int,
                    &mut ep,
                    &mut elen,
                )
            };
            if found {
                let d = crate::f1_tbl_dml_ffi::f1_datum_io::image_datum_rs(
                    ai.u[4] != 0,
                    ai.u[3] as i16,
                    ep,
                    elen,
                )?;
                return Ok((d, false));
            }
        }
        return Ok((0, true));
    }
    let cols_p: *const u8 = unsafe { rd_at(g.sources[g.cur].schema, col_off::SCHEMA_COLS) };
    let def_p = unsafe { cols_p.add(leaf_u * col_off::DEF_SIZE) };
    let d = crate::f1_tbl_dml_ffi::f1_datum_io::value_out_rs(
        g.desc,
        a as c_int,
        def_p.cast(),
        (&raw const g.vec[leaf_u]).cast(),
        at,
    )?;
    Ok((d, false))
}

pub(crate) fn row_tuple_rs(
    g: &mut GscanState,
    pos: u32,
    tid: CItemPointerData,
) -> Result<*mut c_void, SiftError> {
    let old = unsafe { MemoryContextSwitchTo(g.rowcxt) };
    let fill_res = (|| -> Result<(), SiftError> {
        for a in 1..=g.natts {
            let (val, isn) = fill_attr_rs(g, pos, a)?;
            g.values[a - 1] = val;
            g.isnull[a - 1] = isn;
        }
        Ok(())
    })();
    unsafe { MemoryContextSwitchTo(old) };
    fill_res?;
    let relid = tbl_q(Q_REL_OID, g.rel, ptr::null(), 0);
    let mut tid_copy = tid;
    let tup = f1_tup(
        8,
        &[
            g.desc,
            g.values.as_mut_ptr().cast(),
            g.isnull.as_mut_ptr().cast(),
            (&raw mut tid_copy).cast(),
        ],
        &[relid],
        1,
        0,
    )?
    .u[0] as usize as *mut c_void;
    mcxt_reset(g.rowcxt)?;
    Ok(tup)
}

fn cache_sb_rs(g: &mut GscanState, sb: u32) -> Result<(), SiftError> {
    if g.cache_sb == sb {
        return Ok(());
    }
    g.cu.clear();
    g.cache_sb = u32::MAX;
    let old = unsafe { MemoryContextSwitchTo(g.cxt) };
    let res = (|| -> Result<(), SiftError> {
        for s in 0..g.sources.len() {
            let src = g.sources[s].src;
            let mut unit = CSiftColUnitRaw::default();
            let mut sel = CSiftColSelRaw::default();
            let mut ordinal = 0u32;
            let _ = f1_stor_b(
                17,
                &[src, ptr::null_mut()],
                &[u64::from(sb), u64::from(sb + 1)],
                0,
            )?;
            while f1_stor_b(18, &[src, (&raw mut unit).cast()], &[], 0)?.u[0] != 0 {
                let _ = f1_stor_b(
                    19,
                    &[(&raw const unit).cast_mut().cast(), (&raw mut sel).cast()],
                    &[],
                    0,
                )?;
                let n = sel.count;
                let ix = if g.point {
                    f1_stor_b(21, &[(&raw const unit).cast_mut().cast()], &[], 0)?.u[0] as usize
                        as *mut c_void
                } else {
                    ptr::null_mut()
                };
                let (mut tid, mut ord, mut live) = (Vec::new(), Vec::new(), Vec::new());
                if !ix.is_null() {
                    let nw = sel.nwords as usize;
                    live.resize(nw, 0);
                    if nw > 0 {
                        unsafe { ptr::copy_nonoverlapping(sel.bits, live.as_mut_ptr(), nw) };
                    }
                } else {
                    tid.resize(n.max(1) as usize, CItemPointerData::new(0, 0));
                    ord.resize(n as usize + SIFT_COL_IDXPAD, 0);
                    let _ = f1_stor_b(
                        20,
                        &[
                            (&raw const unit).cast_mut().cast(),
                            (&raw const sel).cast_mut().cast(),
                            tid.as_mut_ptr().cast(),
                        ],
                        &[],
                        0,
                    )?;
                    unsafe { sift_col_sel_idx((&raw const sel).cast(), ord.as_mut_ptr()) };
                }
                let (mut xmin, mut cmin) = (Vec::new(), Vec::new());
                let (mut seg, mut useg) = (ptr::null_mut(), 0u32);
                if unsafe { sift_col_unit_ref((&raw const unit).cast(), &mut seg, &mut useg) } {
                    let mut sum = CSiftColVerSum::default();
                    let _ = f1_stor_b(12, &[seg, (&raw mut sum).cast()], &[u64::from(useg)], 0)?;
                    if sum.any {
                        let sbdir: *const u8 = unsafe { rd_at(seg, col_off::SEG_SBDIR) };
                        let nrows: u32 = unsafe {
                            rd_at(sbdir.add(useg as usize * col_off::SBDIR_ELEM).cast(), 4)
                        };
                        xmin.resize(nrows as usize, 0);
                        cmin.resize(nrows as usize, 0);
                        let _ = f1_stor_b(
                            13,
                            &[seg, xmin.as_mut_ptr().cast(), cmin.as_mut_ptr().cast()],
                            &[u64::from(useg)],
                            0,
                        )?;
                        let _ = f1_stor_b(11, &[seg], &[], 0)?;
                    }
                }
                g.cu.push(UnitTids {
                    src: s,
                    ordinal,
                    n,
                    tid,
                    ord,
                    ix,
                    live,
                    xmin,
                    cmin,
                });
                ordinal += 1;
            }
        }
        Ok(())
    })();
    unsafe { MemoryContextSwitchTo(old) };
    res?;
    g.cache_sb = sb;
    g.serial += 1;
    Ok(())
}

pub(crate) fn unit_load_rs(g: &mut GscanState, k: usize, sb: u32) -> Result<(), SiftError> {
    if g.rd_unit == k as c_int && g.rd_serial == g.serial {
        return Ok(());
    }
    let src_idx = g.cu[k].src;
    let ordinal = g.cu[k].ordinal;
    g.rd_unit = -1;
    g.token = g.token.wrapping_add(1);
    g.cur = src_idx;
    let src = g.sources[src_idx].src;
    let _ = f1_stor_b(
        17,
        &[src, ptr::null_mut()],
        &[u64::from(sb), u64::from(sb + 1)],
        0,
    )?;
    for _ in 0..=ordinal {
        if f1_stor_b(18, &[src, (&raw mut g.unit).cast()], &[], 0)?.u[0] == 0 {
            return Err(raise_pg_err(
                R3_ERR_SERIALIZATION_FAILURE,
                &format!("sift_table: the unit {ordinal} of superblock {sb} is gone"),
                None,
                Some(
                    "A concurrent merge or defrag replaced the rows it reads: retry the statement.",
                ),
            ));
        }
    }
    mcxt_reset(g.unitcxt)?;
    let ncols: c_int = unsafe { rd_at(g.sources[g.cur].schema, col_off::SCHEMA_NCOLS) };
    for c in 0..(ncols.max(0) as usize) {
        g.vec[c].n = u32::MAX;
    }
    g.rd_unit = k as c_int;
    g.rd_serial = g.serial;
    Ok(())
}

pub(crate) fn find_tid_rs(
    g: &mut GscanState,
    tid: CItemPointerData,
) -> Result<Option<(usize, u32)>, SiftError> {
    let vb = tid.block();
    let sb = vb / SIFT_SB_PAGES;
    cache_sb_rs(g, sb)?;
    for k in 0..g.cu.len() {
        let u = &g.cu[k];
        if !u.ix.is_null() {
            let pos = f1_stor_b(22, &[u.ix], &[u64::from(sb), tid_key(tid)], 0)?.u[0] as u32;
            if pos != u32::MAX && unsafe { sift_col_bit_test(u.live.as_ptr(), pos) } {
                return Ok(Some((k, pos)));
            }
            continue;
        }
        let start =
            unsafe { sift_rs_f1_gscan_block_start(u.tid.as_ptr().cast::<CItemPointer>(), u.n, vb) };
        let mut j = start as usize;
        while j < u.n as usize && u.tid[j].block() == vb {
            if u.tid[j].ip_posid == tid.ip_posid {
                return Ok(Some((k, u.ord[j])));
            }
            j += 1;
        }
    }
    Ok(None)
}

/* ---- Public Rust API for F1 scan/core/slot modules ---- */

pub(crate) fn gscan_rel_nav_rs(g: *mut c_void) -> (*mut c_void, *mut c_void) {
    // SAFETY: `g` is a valid `*mut GscanState`.
    let gs = unsafe { &*g.cast::<GscanState>() };
    (gs.rel, gs.nav)
}

pub(crate) fn gscan_begin_rs(
    rel: *mut c_void,
    desc: *mut c_void,
    st: *mut c_void,
    dir: *const c_void,
    snapshot: *mut c_void,
    fetch_sb: u32,
) -> Result<*mut c_void, SiftError> {
    let point = fetch_sb != u32::MAX;
    let cxt = f1_xact(22, &[ptr::null_mut()], &[], 1)?.u[0] as usize as *mut c_void;
    let old = unsafe { MemoryContextSwitchTo(cxt) };
    let res = (|| -> Result<*mut c_void, SiftError> {
        let nsegs: c_int = unsafe { rd_at(dir, dir_off::NSEGS) };
        let segs_p: *const CSiftSegEntry = unsafe { ptr_at(dir.cast_mut(), dir_off::SEGS).cast() };
        let own = if point {
            let mut n = 0i64;
            for i in 0..(nsegs.max(0) as usize) {
                let s = unsafe { &*segs_p.add(i) };
                if s.kind == SIFT_SEG_IMMUTABLE && s.sb_lo <= fetch_sb && s.sb_hi >= fetch_sb {
                    n += 1;
                }
            }
            let d = f1_stor_a(0, &[], &[], n)?.u[0] as usize as *mut c_void;
            unsafe {
                ptr::copy_nonoverlapping(dir.cast::<u8>(), d.cast::<u8>(), dir_off::SEGS);
                wr_at::<c_int>(d, dir_off::NSEGS, 0);
            }
            let out_segs: *mut CSiftSegEntry = unsafe { ptr_at(d, dir_off::SEGS).cast() };
            let mut out_n = 0usize;
            for i in 0..(nsegs.max(0) as usize) {
                let s = unsafe { &*segs_p.add(i) };
                if s.kind == SIFT_SEG_IMMUTABLE && s.sb_lo <= fetch_sb && s.sb_hi >= fetch_sb {
                    unsafe { *out_segs.add(out_n) = *s };
                    out_n += 1;
                }
            }
            unsafe { wr_at::<c_int>(d, dir_off::NSEGS, out_n as c_int) };
            d
        } else {
            f1_stor_a(1, &[dir.cast_mut()], &[], 0)?.u[0] as usize as *mut c_void
        };
        let own_n: usize = unsafe { rd_at::<c_int>(own, dir_off::NSEGS).max(0) as usize };
        let own_segs: *const CSiftSegEntry = unsafe { ptr_at(own, dir_off::SEGS).cast() };
        let vers = unsafe { sift_tbl_vers_build(rel, st, own, cxt) };
        let mut vis_arg = Box::new(VisArg {
            rel,
            ss: CSiftTblScanState {
                st,
                wbuf: ptr::null_mut(),
                nwbuf: 0,
                _pad: 0,
                vers,
                snapshot,
            },
        });
        let vis = CSiftColVisibility {
            sb: gscan_vis_sb,
            page: gscan_vis_pg,
            rows: ptr::null(),
            arg: (&raw mut *vis_arg).cast(),
            stream: ptr::null(),
        };
        let rowcxt = mcxt_create_small(cxt, c"sift_table group row")?;
        let unitcxt = f1_xact(22, &[cxt], &[], i64::from(!point))?.u[0] as usize as *mut c_void;
        let wincxt = if point {
            mcxt_create_small(cxt, c"sift_table group window")?
        } else {
            f1_xact(23, &[cxt], &[], 0)?.u[0] as usize as *mut c_void
        };
        let natts = f1_tup(20, &[desc], &[], 0, 0)?.u[0] as usize;
        let win_rows = sift_rs_f1_gscan_win_rows(
            point,
            unsafe { sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1) as u64 },
            natts as c_int,
        );
        let mut schemas: Vec<*const c_void> = Vec::new();
        let mut layouts: Vec<*const c_void> = vec![ptr::null(); own_n.max(1)];
        let mut ncols = 0usize;
        for i in 0..own_n {
            let s = unsafe { &*own_segs.add(i) };
            if s.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let sc = schema_of_rs(rel, st, s)?;
            layouts[i] = sc;
            if !schemas.contains(&sc) {
                schemas.push(sc);
            }
            let nc: c_int = unsafe { rd_at(sc, col_off::SCHEMA_NCOLS) };
            ncols = ncols.max(nc.max(0) as usize);
        }
        let next_vb = tbl_q(Q_F1_DIR_FIELDS, dir, ptr::null(), 1);
        let sbs = (next_vb / u64::from(SIFT_SB_PAGES) + 1) as u32;
        let mut sources = Vec::with_capacity(schemas.len());
        for &sc in &schemas {
            let nc = unsafe { rd_at::<c_int>(sc, col_off::SCHEMA_NCOLS).max(0) as usize };
            let src = f1_stor_b(
                15,
                &[
                    rel,
                    sc.cast_mut(),
                    own,
                    layouts.as_mut_ptr().cast(),
                    (&raw const vis).cast_mut().cast(),
                    cxt,
                ],
                &[u64::from(sbs)],
                0,
            )?
            .u[0] as usize as *mut c_void;
            let mut atts = vec![0 as c_int; nc];
            let mut hp = vec![false; nc];
            let cols_p: *const u8 = unsafe { rd_at(sc, col_off::SCHEMA_COLS) };
            for i in 0..nc {
                let d = unsafe { cols_p.add(i * col_off::DEF_SIZE) };
                atts[i] = unsafe { i32::from(rd_at::<i16>(d.cast(), col_off::DEF_ATTNO)) };
                let path_p: *const c_char = unsafe { rd_at(d.cast(), col_off::DEF_PATH) };
                hp[i] = !path_p.is_null() && unsafe { *path_p != 0 };
            }
            let mut leaf = vec![-1 as c_int; natts + 1];
            let exc = unsafe {
                sift_rs_f1_gscan_src_map(
                    natts as c_int,
                    if nc > 0 { atts.as_ptr() } else { ptr::null() },
                    if nc > 0 { hp.as_ptr() } else { ptr::null() },
                    nc as c_int,
                    leaf.as_mut_ptr(),
                )
            };
            sources.push(GroupSrc {
                src,
                schema: sc,
                leaf,
                exc,
            });
        }
        let nav = sift_rs_f1_gnav_new(sources.len() as c_int);
        let gs = GscanState {
            rel,
            st,
            desc,
            snapshot,
            cxt,
            rowcxt,
            unitcxt,
            wincxt,
            nav,
            _vis_arg: vis_arg,
            sources,
            cur: 0,
            unit: CSiftColUnitRaw::default(),
            vec: vec![CSiftColVecRaw::default(); ncols.max(1)],
            vwin: vec![false; ncols.max(1)],
            token: 0,
            win_token: 0,
            win_lo: 0,
            win_n: 0,
            win_rows,
            natts,
            values: vec![0; natts],
            isnull: vec![false; natts],
            cu: Vec::new(),
            cache_sb: u32::MAX,
            serial: 0,
            rd_unit: -1,
            rd_serial: 0,
            point,
            refs: 0,
            ended: false,
            cached: false,
            plain: false,
            hidden: false,
            want: ptr::null_mut(),
            tids: Vec::new(),
            ord: Vec::new(),
            useg: ptr::null_mut(),
            uu: 0,
            usum: CSiftColVerSum::default(),
            xm: Vec::new(),
            cm: Vec::new(),
        };
        Ok(box_in_mcxt(cxt, gs)?.cast())
    })();
    unsafe { MemoryContextSwitchTo(old) };
    res
}

pub(crate) fn gscan_park_rs(g: *mut c_void) -> Result<(), SiftError> {
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    for s in &gs.sources {
        let _ = f1_stor_b(16, &[s.src], &[], 0)?;
    }
    Ok(())
}

pub(crate) fn gscan_end_rs(g: *mut c_void) -> Result<(), SiftError> {
    gscan_park_rs(g)?;
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    gs.ended = true;
    let (refs, cxt) = (gs.refs, gs.cxt);
    if refs == 0 {
        mcxt_delete(cxt)?;
    }
    Ok(())
}

pub(crate) fn gscan_ref_rs(g: *mut c_void) {
    unsafe { (*g.cast::<GscanState>()).refs += 1 };
}

pub(crate) fn gscan_unref_rs(g: *mut c_void) {
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    gs.refs -= 1;
    if gs.refs == 0 && gs.ended && !gs.cached {
        let cxt = gs.cxt;
        let _ = mcxt_delete(cxt);
    }
}

pub(crate) fn gscan_range_rs(g: *mut c_void, sb_lo: u32, sb_hi: u32) {
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    gs.rd_unit = -1;
    unsafe { sift_rs_f1_gnav_range(gs.nav, sb_lo, sb_hi) };
}

pub(crate) fn gscan_plain_rs(g: *const c_void) -> bool {
    unsafe { (*g.cast::<GscanState>()).plain }
}

pub(crate) fn gscan_want_rs(g: *mut c_void, want: *mut c_void) {
    unsafe { (*g.cast::<GscanState>()).want = want };
}

pub(crate) fn gscan_cursor_rs(g: *const c_void) -> (u32, CItemPointerData, u32) {
    let gs = unsafe { &*g.cast::<GscanState>() };
    let idx = unsafe { sift_rs_f1_gnav_last_idx(gs.nav) } as usize;
    (gs.token, gs.tids[idx], gs.ord[idx])
}

pub(crate) fn gscan_tuple_rs(g: *mut c_void) -> Result<*mut c_void, SiftError> {
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    let idx = unsafe { sift_rs_f1_gnav_last_idx(gs.nav) } as usize;
    let (pos, tid) = (gs.ord[idx], gs.tids[idx]);
    row_tuple_rs(gs, pos, tid)
}

pub(crate) fn gscan_fill_rs(
    g: *mut c_void,
    token: u32,
    pos: u32,
    from: c_int,
    to: c_int,
    values: *mut c_void,
    isnull: *mut c_void,
) -> Result<bool, SiftError> {
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    if gs.token != token {
        return Ok(false);
    }
    let vals = values.cast::<u64>();
    let isn = isnull.cast::<bool>();
    let res = (|| -> Result<(), SiftError> {
        for col in (from + 1)..=to {
            let need =
                gs.want.is_null() || f1_tup(21, &[gs.want], &[], i64::from(col), 0)?.u[0] != 0;
            let (v, nl) = if need {
                fill_attr_rs(gs, pos, col as usize)?
            } else {
                (0, true)
            };
            unsafe {
                *vals.add((col - 1) as usize) = v;
                *isn.add((col - 1) as usize) = nl;
            }
        }
        Ok(())
    })();
    if gs.point {
        let _ = gscan_park_rs(g);
    }
    res?;
    Ok(true)
}

pub(crate) fn gscan_block_rs(
    g: *mut c_void,
    vblock: u32,
    offmask: *const u64,
    out_tups: *mut *mut c_void,
    xmin: *mut u32,
    cmin: *mut u32,
    lazy: *mut CSiftTblBlockRow,
) -> Result<c_int, SiftError> {
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    let sb = vblock / SIFT_SB_PAGES;
    cache_sb_rs(gs, sb)?;
    let mut nout = 0usize;
    for k in 0..gs.cu.len() {
        let n = gs.cu[k].n as usize;
        let first = unsafe {
            sift_rs_f1_gscan_block_start(
                gs.cu[k].tid.as_ptr().cast::<CItemPointer>(),
                n as u32,
                vblock,
            )
        } as usize;
        let mut last = first;
        while last < n && gs.cu[k].tid[last].block() == vblock {
            last += 1;
        }
        for j in first..last {
            let tid = gs.cu[k].tid[j];
            if !offmask.is_null()
                && !unsafe { sift_col_bit_test(offmask, u32::from(tid.ip_posid) - 1) }
            {
                continue;
            }
            unit_load_rs(gs, k, sb)?;
            let pos = gs.cu[k].ord[j];
            let (xm_v, cm_v) = if !gs.cu[k].xmin.is_empty() {
                (gs.cu[k].xmin[pos as usize], gs.cu[k].cmin[pos as usize])
            } else {
                (0, 0)
            };
            if !lazy.is_null() {
                unsafe {
                    *lazy.add(nout) = CSiftTblBlockRow {
                        tid,
                        _pad: 0,
                        token: gs.token,
                        pos,
                        xmin: xm_v,
                        cmin: cm_v,
                    };
                }
                nout += 1;
                continue;
            }
            if !xmin.is_null() {
                unsafe {
                    *xmin.add(nout) = xm_v;
                    *cmin.add(nout) = cm_v;
                }
            }
            let tup = row_tuple_rs(gs, pos, tid)?;
            unsafe { *out_tups.add(nout) = tup };
            nout += 1;
        }
    }
    Ok(nout as c_int)
}

pub(crate) fn gscan_nav_io_impl(
    g: *mut c_void,
    op: c_int,
    src: c_int,
    a: u32,
    b: u32,
    rv_out: *mut c_void,
) -> Result<(u32, bool), SiftError> {
    if op == 4 {
        return Err(raise_pg_err(
            R3_ERR_SERIALIZATION_FAILURE,
            &format!("sift_table: the unit {a} of superblock {b} is gone"),
            None,
            Some("A concurrent merge or defrag replaced the rows it reads: retry the statement."),
        ));
    }
    let gs = unsafe { &mut *g.cast::<GscanState>() };
    match op {
        1 => {
            let _ = f1_stor_b(
                17,
                &[gs.sources[src as usize].src, ptr::null_mut()],
                &[u64::from(a), u64::from(b)],
                0,
            )?;
            Ok((0, false))
        }
        2 => {
            let ok = f1_stor_b(
                18,
                &[gs.sources[src as usize].src, (&raw mut gs.unit).cast()],
                &[],
                0,
            )?
            .u[0]
                != 0;
            Ok((if ok { gs.unit.sb } else { 0 }, ok))
        }
        3 => {
            let lo = u64::from(gs.unit.sb) * SB_KEYS;
            let mut state = SIFT_TBL_VER_ALL;
            gs.cur = src as usize;
            gs.rd_unit = -1;
            gs.token = gs.token.wrapping_add(1);
            mcxt_reset(gs.unitcxt)?;
            gs.xm.clear();
            gs.cm.clear();
            gs.usum = CSiftColVerSum::default();
            if unsafe { sift_col_unit_ref((&raw const gs.unit).cast(), &mut gs.useg, &mut gs.uu) } {
                let _ = f1_stor_b(
                    12,
                    &[gs.useg, (&raw mut gs.usum).cast()],
                    &[u64::from(gs.uu)],
                    0,
                )?;
                state =
                    unsafe { sift_tbl_ver_state(gs.rel, gs.snapshot, (&raw const gs.usum).cast()) };
            }
            gs.hidden = state == SIFT_TBL_VER_NONE;
            let ncols: c_int = unsafe { rd_at(gs.sources[gs.cur].schema, col_off::SCHEMA_NCOLS) };
            for c in 0..(ncols.max(0) as usize) {
                gs.vec[c].n = u32::MAX;
            }
            if gs.hidden {
                gs.tids.clear();
                gs.ord.clear();
                gs.plain = false;
                return Ok((0, false));
            }
            let old = unsafe { MemoryContextSwitchTo(gs.unitcxt) };
            let sel_res = (|| -> Result<u32, SiftError> {
                let mut sel = CSiftColSelRaw::default();
                let _ = f1_stor_b(
                    19,
                    &[
                        (&raw const gs.unit).cast_mut().cast(),
                        (&raw mut sel).cast(),
                    ],
                    &[],
                    0,
                )?;
                let n = sel.count;
                gs.tids
                    .resize(n.max(1) as usize, CItemPointerData::new(0, 0));
                gs.ord.resize(n as usize + SIFT_COL_IDXPAD, 0);
                let _ = f1_stor_b(
                    20,
                    &[
                        (&raw const gs.unit).cast_mut().cast(),
                        (&raw const sel).cast_mut().cast(),
                        gs.tids.as_mut_ptr().cast(),
                    ],
                    &[],
                    0,
                )?;
                unsafe { sift_col_sel_idx((&raw const sel).cast(), gs.ord.as_mut_ptr()) };
                Ok(n)
            })();
            unsafe { MemoryContextSwitchTo(old) };
            let n = sel_res?;
            let tomb = unsafe { ptr_at(gs.st, rel_off::TOMB) };
            gs.plain = !unsafe { sift_tomb_any(tomb.cast(), lo, lo + SB_KEYS - 1) }
                && state == SIFT_TBL_VER_ALL;
            Ok((n, false))
        }
        5 => {
            let i = a as usize;
            let rv = unsafe { &mut *rv_out.cast::<CSiftTblRowVer>() };
            *rv = CSiftTblRowVer {
                key: unsafe { sift_key_from_tid(&gs.tids[i]) },
                wbuf: false,
                _pad0: [0; 3],
                xmin: 0,
                cmin: 0,
                flags: 0,
                _pad1: [0; 2],
                token: 0,
                _pad2: 0,
                tuple: ptr::null_mut(),
            };
            if gs.usum.any && !gs.plain {
                if gs.xm.is_empty() {
                    let sbdir: *const u8 = unsafe { rd_at(gs.useg, col_off::SEG_SBDIR) };
                    let nrows: u32 =
                        unsafe { rd_at(sbdir.add(gs.uu as usize * col_off::SBDIR_ELEM).cast(), 4) };
                    gs.xm.resize(nrows as usize, 0);
                    gs.cm.resize(nrows as usize, 0);
                    let _ = f1_stor_b(
                        13,
                        &[
                            gs.useg,
                            gs.xm.as_mut_ptr().cast(),
                            gs.cm.as_mut_ptr().cast(),
                        ],
                        &[u64::from(gs.uu)],
                        0,
                    )?;
                    let _ = f1_stor_b(11, &[gs.useg], &[], 0)?;
                }
                let idx = gs.ord[i] as usize;
                rv.xmin = gs.xm[idx];
                rv.cmin = gs.cm[idx];
            }
            Ok((0, false))
        }
        _ => Ok((0, false)),
    }
}

/* ---- Fetch-scan cache (sift_tbl_fetch_trim, group_locate, group_fetch) ---- */

pub(crate) use crate::f1_tbl_dml_ffi::f1_gscan_fetch::{
    fetch_trim_rs, group_fetch_rs, group_locate_rs, schema_of_rs,
};

#[allow(dead_code)]
fn _keep_size() {
    let _ = size_of::<VisArg>();
}
