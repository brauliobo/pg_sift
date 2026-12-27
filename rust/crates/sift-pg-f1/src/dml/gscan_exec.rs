use crate::dml::c_prims::{
    CSiftColSelRaw, CSiftColUnitRaw, CSiftColVecRaw, CSiftColVerSum, CSiftColVisibility,
    CSiftTblScanState, MemoryContextSwitchTo, box_in_mcxt, col_off, dir_off, mcxt_create_small,
    mcxt_delete, mcxt_reset, ptr_at, rd_at, rel_off, sift_col_bit_test, sift_key_from_tid, wr_at,
};
use crate::dml::core_gscan::{sift_rs_f1_gscan_src_map, sift_rs_f1_gscan_win_bounds};
use crate::dml::core_orch::{sift_tbl_vers_build, sift_tbl_vers_sb};
use crate::dml::leaf::{
    Q_F1_DIR_FIELDS, SIFT_COL_IDXPAD, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEG_IMMUTABLE,
    tid_key,
};
use crate::dml::mvcc::{CSiftTblRowVer, sift_tbl_ver_state};
use crate::dml::promote_gscan::{
    sift_rs_f1_gnav_free, sift_rs_f1_gnav_last_idx, sift_rs_f1_gnav_new, sift_rs_f1_gnav_range,
};
use crate::dml::scan::CSiftTblBlockRow;
use crate::dml::scan::exec::sift_tbl_filter_page_vers;
use crate::dml::scan::reader::{
    CItemPointer, sift_rs_f1_gscan_block_start, sift_rs_f1_gscan_exc_find,
    sift_rs_f1_gscan_win_rows,
};
use crate::host::sift_mem_budget_bytes;
use crate::scan::read::ops::sift_col_unit_ref;
use crate::scan::source::ops::sift_col_sel_idx;
use crate::store::types::CSiftSegEntry;
use crate::table::common::{TABLE_ERR_SERIALIZATION_FAILURE, raise_pg_err};
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use crate::tomb::entry::sift_tomb_any;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
const SB_KEYS: u64 = (SIFT_SB_PAGES as u64) << 16;
#[repr(C)]
struct VisArg {
    rel: *mut sift_abi::HostRel,
    ss: CSiftTblScanState,
}
pub(crate) struct GroupSrc {
    pub(crate) src: *mut crate::abi::src::SiftColSourceC,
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
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) st: *mut sift_abi::HostTableState,
    pub(crate) desc: *mut c_void,
    pub(crate) snapshot: *mut sift_abi::HostSnap,
    pub(crate) cxt: *mut sift_abi::HostMemCtx,
    pub(crate) rowcxt: *mut sift_abi::HostMemCtx,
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
    useg: *mut sift_pg_col::host::types::SiftColSegmentC,
    uu: u32,
    usum: CSiftColVerSum,
    xm: Vec<u32>,
    cm: Vec<u32>,
}
impl Drop for GscanState {
    fn drop(&mut self) {
        if !self.nav.is_null() {
            unsafe { sift_rs_f1_gnav_free(self.nav) };
            self.nav = ptr::null_mut();
        }
    }
}
unsafe extern "C" fn gscan_vis_sb(arg: *mut c_void, sb: u32, pm: *mut u64) {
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
    unsafe {
        let v = &*arg.cast::<VisArg>();
        sift_tbl_filter_page_vers(v.rel, &v.ss, blk, om, false)
    }
}
fn ensure_window_rs(g: &mut GscanState, pos: u32, col: usize) -> Result<u32, SiftError> {
    unsafe {
        let windowed = if g.vec[col].n == u32::MAX {
            crate::dml::stor_direct::col_leaf_windowed(
                col as i64,
                (&raw const g.unit).cast_mut().cast(),
            )? != 0
        } else {
            g.vwin[col]
        };
        if windowed && (g.win_token != g.token || pos.wrapping_sub(g.win_lo) >= g.win_n) {
            mcxt_reset(g.wincxt.cast())?;
            let ncols: c_int = rd_at(g.sources[g.cur].schema, col_off::SCHEMA_NCOLS);
            for c in 0..(ncols.max(0) as usize) {
                if g.vwin[c] {
                    g.vec[c].n = u32::MAX;
                    g.vwin[c] = false;
                }
            }
            let unit_nrows: u32 = rd_at(&raw const g.unit, col_off::UNIT_NROWS);
            sift_rs_f1_gscan_win_bounds(pos, g.win_rows, unit_nrows, &mut g.win_lo, &mut g.win_n);
            g.win_token = g.token;
        }
        if g.vec[col].n == u32::MAX {
            let mut rd = CSiftColVecRaw::default();
            if windowed {
                crate::dml::stor_direct::col_read_rows(
                    col as i64,
                    (&raw const g.unit).cast_mut().cast(),
                    (&raw mut rd).cast(),
                    g.wincxt.cast(),
                    u64::from(g.win_lo),
                    u64::from(g.win_n),
                )?;
            } else {
                let old = MemoryContextSwitchTo(g.unitcxt.cast());
                let r = crate::dml::stor_direct::col_read(
                    col as i64,
                    (&raw const g.unit).cast_mut().cast(),
                    ptr::null_mut(),
                    (&raw mut rd).cast(),
                );
                MemoryContextSwitchTo(old);
                r?;
            }
            g.vec[col] = rd;
            g.vwin[col] = windowed;
        }
        Ok(if windowed { pos - g.win_lo } else { pos })
    }
}
fn fill_attr_rs(g: &mut GscanState, pos: u32, a: usize) -> Result<(u64, bool), SiftError> {
    unsafe {
        let ai = crate::table::f2::leaf_fast::tuple_attr(a as i64, g.desc)?;
        if ai.dropped != 0 {
            return Ok((0, true));
        }
        let leaf = g.sources[g.cur].leaf[a];
        if leaf < 0 {
            let m = crate::table::f2::pg::missing_attr(g.desc, a as i32)?;
            return Ok(((m.datum as u64), m.is_null));
        }
        let leaf_u = leaf as usize;
        let at = ensure_window_rs(g, pos, leaf_u)?;
        let nulls: *const u64 = rd_at(&raw const g.vec[leaf_u], col_off::VEC_NULLS);
        if !nulls.is_null() && sift_col_bit_test(nulls, at) {
            let ovf: *const u64 = rd_at(&raw const g.vec[leaf_u], col_off::VEC_OVF);
            if !ovf.is_null() && sift_col_bit_test(ovf, at) {
                let exc = g.sources[g.cur].exc as usize;
                let eat = ensure_window_rs(g, pos, exc)? as usize;
                let vbytes: *const u8 = rd_at(&raw const g.vec[exc], col_off::VEC_VBYTES);
                let voff: *const u64 = rd_at(&raw const g.vec[exc], col_off::VEC_VOFF);
                let (off0, off1) = (*voff.add(eat), *voff.add(eat + 1));
                let (mut ep, mut elen) = (ptr::null::<u8>(), 0u32);
                let found = sift_rs_f1_gscan_exc_find(
                    vbytes.add(off0 as usize),
                    (off1 - off0) as u32,
                    a as c_int,
                    &mut ep,
                    &mut elen,
                );
                if found {
                    let d = crate::dml::datum_io::image_datum_rs(
                        ai.byval != 0,
                        ai.length as i16,
                        ep,
                        elen,
                    )?;
                    return Ok((d, false));
                }
            }
            return Ok((0, true));
        }
        let cols_p: *const u8 = rd_at(g.sources[g.cur].schema, col_off::SCHEMA_COLS);
        let def_p = cols_p.add(leaf_u * col_off::DEF_SIZE);
        let d = crate::dml::datum_io::value_out_rs(
            g.desc,
            a as c_int,
            def_p.cast(),
            (&raw const g.vec[leaf_u]).cast(),
            at,
        )?;
        Ok((d, false))
    }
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
    let relid = tbl_q(Q_REL_OID, g.rel.cast(), ptr::null(), 0);
    let tup = crate::table::f2::tuple::form_index_tuple(
        g.desc,
        g.values.as_mut_ptr().cast(),
        g.isnull.as_mut_ptr().cast(),
        tid,
        relid as u32,
    )?;
    mcxt_reset(g.rowcxt)?;
    Ok(tup)
}
fn cache_sb_rs(g: &mut GscanState, sb: u32) -> Result<(), SiftError> {
    unsafe {
        if g.cache_sb == sb {
            return Ok(());
        }
        g.cu.clear();
        g.cache_sb = u32::MAX;
        let old = MemoryContextSwitchTo(g.cxt);
        let res = (|| -> Result<(), SiftError> {
            for s in 0..g.sources.len() {
                let src = g.sources[s].src;
                let mut unit = CSiftColUnitRaw::default();
                let (mut sel, mut ordinal) = (CSiftColSelRaw::default(), 0u32);
                crate::dml::stor_direct::col_begin_zones(
                    0,
                    src,
                    ptr::null_mut(),
                    u64::from(sb),
                    u64::from(sb + 1),
                )?;
                while crate::dml::stor_direct::col_next(src, (&raw mut unit).cast())? != 0 {
                    crate::dml::stor_direct::col_sel_all(
                        (&raw const unit).cast_mut().cast(),
                        (&raw mut sel).cast(),
                    )?;
                    let n = sel.count;
                    let ix = if g.point {
                        crate::dml::stor_direct::col_unit_index(
                            (&raw const unit).cast_mut().cast(),
                        )? as usize as *mut c_void
                    } else {
                        ptr::null_mut()
                    };
                    let (mut tid, mut ord, mut live) = (Vec::new(), Vec::new(), Vec::new());
                    if !ix.is_null() {
                        let nw = sel.nwords as usize;
                        live.resize(nw, 0);
                        if nw > 0 {
                            ptr::copy_nonoverlapping(sel.bits, live.as_mut_ptr(), nw);
                        }
                    } else {
                        tid.resize(n.max(1) as usize, CItemPointerData::new(0, 0));
                        ord.resize(n as usize + SIFT_COL_IDXPAD, 0);
                        crate::dml::stor_direct::col_tids(
                            (&raw const unit).cast_mut().cast(),
                            (&raw const sel).cast_mut().cast(),
                            tid.as_mut_ptr().cast(),
                        )?;
                        sift_col_sel_idx((&raw const sel).cast(), ord.as_mut_ptr());
                    }
                    let (mut xmin, mut cmin) = (Vec::new(), Vec::new());
                    let (mut seg, mut useg) = (ptr::null_mut(), 0u32);
                    if sift_col_unit_ref((&raw const unit).cast(), &mut seg, &mut useg) {
                        let mut sum = CSiftColVerSum::default();
                        crate::dml::stor_direct::cseg_ver_sum(
                            seg,
                            (&raw mut sum).cast(),
                            u64::from(useg),
                        )?;
                        if sum.any {
                            let sbdir: *const u8 = rd_at(seg, col_off::SEG_SBDIR);
                            let nrows: u32 =
                                rd_at(sbdir.add(useg as usize * col_off::SBDIR_ELEM), 4);
                            xmin.resize(nrows as usize, 0);
                            cmin.resize(nrows as usize, 0);
                            crate::dml::stor_direct::cseg_ver_unit(
                                seg,
                                xmin.as_mut_ptr().cast(),
                                cmin.as_mut_ptr().cast(),
                                u64::from(useg),
                            )?;
                            crate::dml::stor_direct::cseg_close(seg)?;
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
        MemoryContextSwitchTo(old);
        res?;
        g.cache_sb = sb;
        g.serial += 1;
        Ok(())
    }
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
    crate::dml::stor_direct::col_begin_zones(
        0,
        src,
        ptr::null_mut(),
        u64::from(sb),
        u64::from(sb + 1),
    )?;
    for _ in 0..=ordinal {
        if crate::dml::stor_direct::col_next(src, (&raw mut g.unit).cast())? == 0 {
            return Err(raise_pg_err(
                TABLE_ERR_SERIALIZATION_FAILURE,
                &format!("sift_table: the unit {ordinal} of superblock {sb} is gone"),
                None,
                Some(
                    "A concurrent merge or defrag replaced the rows it reads: retry the statement.",
                ),
            ));
        }
    }
    mcxt_reset(g.unitcxt.cast())?;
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
    unsafe {
        let vb = tid.block();
        let sb = vb / SIFT_SB_PAGES;
        cache_sb_rs(g, sb)?;
        for k in 0..g.cu.len() {
            let u = &g.cu[k];
            if !u.ix.is_null() {
                let pos = crate::dml::stor_direct::col_unit_index_find(
                    u.ix,
                    u64::from(sb),
                    tid_key(tid),
                )? as u32;
                if pos != u32::MAX && sift_col_bit_test(u.live.as_ptr(), pos) {
                    return Ok(Some((k, pos)));
                }
                continue;
            }
            let start = sift_rs_f1_gscan_block_start(
                opt_slice(u.tid.as_ptr().cast::<CItemPointer>(), u.n as usize),
                u.n,
                vb,
            );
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
}
/* ---- Public Rust API for F1 scan/core/slot modules ---- */
pub(crate) fn gscan_rel_nav_rs(g: &GscanState) -> (*mut sift_abi::HostRel, *mut c_void) {
    let gs = g;
    (gs.rel, gs.nav)
}
pub(crate) fn gscan_begin_rs(
    rel: *mut sift_abi::HostRel,
    desc: *mut c_void,
    st: *mut sift_abi::HostTableState,
    dir: *const c_void,
    snapshot: *mut sift_abi::HostSnap,
    fetch_sb: u32,
) -> Result<*mut GscanState, SiftError> {
    unsafe {
        let point = fetch_sb != u32::MAX;
        let cxt = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
        let old = MemoryContextSwitchTo(cxt.cast());
        let res = (|| -> Result<*mut GscanState, SiftError> {
            let nsegs: c_int = rd_at(dir, dir_off::NSEGS);
            let segs_p: *const CSiftSegEntry = ptr_at(dir.cast_mut(), dir_off::SEGS).cast();
            let own = if point {
                let mut n = 0i64;
                for s in opt_slice(segs_p, nsegs.max(0) as usize) {
                    if s.kind == SIFT_SEG_IMMUTABLE && s.sb_lo <= fetch_sb && s.sb_hi >= fetch_sb {
                        n += 1;
                    }
                }
                let d = crate::dml::stor_direct::alloc_directory(n)?;
                ptr::copy_nonoverlapping(dir.cast::<u8>(), d.cast::<u8>(), dir_off::SEGS);
                wr_at::<c_int>(d, dir_off::NSEGS, 0);
                let out_segs: *mut CSiftSegEntry = ptr_at(d, dir_off::SEGS).cast();
                let mut out_n = 0usize;
                for s in opt_slice(segs_p, nsegs.max(0) as usize) {
                    if s.kind == SIFT_SEG_IMMUTABLE && s.sb_lo <= fetch_sb && s.sb_hi >= fetch_sb {
                        *out_segs.add(out_n) = *s;
                        out_n += 1;
                    }
                }
                wr_at::<c_int>(d, dir_off::NSEGS, out_n as c_int);
                d
            } else {
                crate::table::f2::pg::dir_copy(dir.cast_mut())?
            };
            let own_n: usize = rd_at::<c_int>(own, dir_off::NSEGS).max(0) as usize;
            let own_segs: *const CSiftSegEntry = ptr_at(own, dir_off::SEGS).cast();
            let vers = sift_tbl_vers_build(rel, st, own, cxt.cast());
            let mut vis_arg = Box::new(VisArg {
                rel,
                ss: CSiftTblScanState {
                    st: st.cast(),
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
            let rowcxt = mcxt_create_small(cxt.cast(), c"sift_table group row")?;
            let unitcxt = crate::table::f2::pg::alloc_context(cxt, !point)?;
            let wincxt = if point {
                mcxt_create_small(cxt.cast(), c"sift_table group window")?
            } else {
                crate::table::f2::pg::window_context(cxt)?.cast()
            };
            let natts = crate::table::f2::leaf_fast::natts(desc)? as usize;
            let win_rows = sift_rs_f1_gscan_win_rows(
                point,
                sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1) as u64,
                natts as c_int,
            );
            let mut schemas: Vec<*const c_void> = Vec::new();
            let mut layouts: Vec<*const c_void> = vec![ptr::null(); own_n.max(1)];
            let mut ncols = 0usize;
            for (i, s) in opt_slice(own_segs, own_n).iter().enumerate() {
                if s.kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let sc = schema_of_rs(rel, st, s)?;
                layouts[i] = sc;
                if !schemas.contains(&sc) {
                    schemas.push(sc);
                }
                let nc: c_int = rd_at(sc, col_off::SCHEMA_NCOLS);
                ncols = ncols.max(nc.max(0) as usize);
            }
            let next_vb = tbl_q(Q_F1_DIR_FIELDS, dir, ptr::null(), 1);
            let sbs = (next_vb / u64::from(SIFT_SB_PAGES) + 1) as u32;
            let mut sources = Vec::with_capacity(schemas.len());
            for &sc in &schemas {
                let nc = rd_at::<c_int>(sc, col_off::SCHEMA_NCOLS).max(0) as usize;
                let src = crate::dml::stor_direct::col_open_table(
                    rel,
                    sc.cast_mut(),
                    own,
                    layouts.as_mut_ptr().cast(),
                    (&raw const vis).cast_mut().cast(),
                    cxt.cast(),
                    u64::from(sbs),
                )? as usize as *mut crate::abi::src::SiftColSourceC;
                let mut atts = vec![0; nc];
                let mut hp = vec![false; nc];
                let cols_p: *const u8 = rd_at(sc, col_off::SCHEMA_COLS);
                for i in 0..nc {
                    let d = cols_p.add(i * col_off::DEF_SIZE);
                    atts[i] = i32::from(rd_at::<i16>(d, col_off::DEF_ATTNO));
                    let path_p: *const c_char = rd_at(d, col_off::DEF_PATH);
                    hp[i] = !path_p.is_null() && *path_p != 0;
                }
                let mut leaf = vec![-1; natts + 1];
                let exc = sift_rs_f1_gscan_src_map(
                    natts as c_int,
                    opt_slice(
                        if nc > 0 { atts.as_ptr() } else { ptr::null() },
                        (nc as c_int).max(0) as usize,
                    ),
                    opt_slice(
                        if nc > 0 { hp.as_ptr() } else { ptr::null() },
                        (nc as c_int).max(0) as usize,
                    ),
                    nc as c_int,
                    opt_slice_mut(leaf.as_mut_ptr(), ((natts as c_int).max(0) as usize) + 1),
                );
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
                cxt: cxt.cast(),
                rowcxt,
                unitcxt,
                wincxt: wincxt.cast(),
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
            box_in_mcxt(cxt.cast(), gs)
        })();
        MemoryContextSwitchTo(old);
        res
    }
}
pub(crate) fn gscan_park_rs(gs: &GscanState) -> Result<(), SiftError> {
    for s in &gs.sources {
        crate::dml::stor_direct::col_close(s.src)?;
    }
    Ok(())
}
pub(crate) fn gscan_end_rs(g: *mut GscanState) -> Result<(), SiftError> {
    let gs = unsafe { &mut *g };
    gscan_park_rs(gs)?;
    gs.ended = true;
    let (refs, cxt) = (gs.refs, gs.cxt);
    if refs == 0 {
        mcxt_delete(cxt)?;
    }
    Ok(())
}
pub(crate) fn gscan_ref_rs(g: &mut GscanState) {
    g.refs += 1;
}
pub(crate) fn gscan_unref_rs(g: *mut GscanState) {
    let gs = unsafe { &mut *g };
    gs.refs -= 1;
    if gs.refs == 0 && gs.ended && !gs.cached {
        let cxt = gs.cxt;
        let _ = mcxt_delete(cxt);
    }
}
pub(crate) fn gscan_range_rs(g: *mut GscanState, sb_lo: u32, sb_hi: u32) {
    unsafe {
        let gs = &mut *g;
        gs.rd_unit = -1;
        sift_rs_f1_gnav_range(gs.nav, sb_lo, sb_hi);
    }
}
pub(crate) fn gscan_plain_rs(g: *const GscanState) -> bool {
    unsafe { (*g).plain }
}
pub(crate) fn gscan_want_rs(g: *mut GscanState, want: *mut c_void) {
    unsafe { (*g).want = want };
}
pub(crate) fn gscan_cursor_rs(g: *const GscanState) -> (u32, CItemPointerData, u32) {
    unsafe {
        let gs = &*g;
        let idx = sift_rs_f1_gnav_last_idx(gs.nav) as usize;
        (gs.token, gs.tids[idx], gs.ord[idx])
    }
}
pub(crate) fn gscan_tuple_rs(g: *mut GscanState) -> Result<*mut c_void, SiftError> {
    unsafe {
        let gs = &mut *g;
        let idx = sift_rs_f1_gnav_last_idx(gs.nav) as usize;
        let (pos, tid) = (gs.ord[idx], gs.tids[idx]);
        row_tuple_rs(gs, pos, tid)
    }
}
pub(crate) fn gscan_fill_rs(
    g: *mut GscanState,
    token: u32,
    pos: u32,
    from: c_int,
    to: c_int,
    vals: *mut u64,
    isn: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let gs = &mut *g;
        if gs.token != token {
            return Ok(false);
        }
        let res = (|| -> Result<(), SiftError> {
            for col in (from + 1)..=to {
                let need = gs.want.is_null()
                    || crate::table::f2::leaf_fast::attr_member(i64::from(col), gs.want)? != 0;
                let (v, nl) = if need {
                    fill_attr_rs(gs, pos, col as usize)?
                } else {
                    (0, true)
                };
                *vals.add((col - 1) as usize) = v;
                *isn.add((col - 1) as usize) = nl;
            }
            Ok(())
        })();
        if gs.point {
            let _ = gscan_park_rs(gs);
        }
        res?;
        Ok(true)
    }
}
pub(crate) fn gscan_block_rs(
    g: *mut GscanState,
    vblock: u32,
    offmask: *const u64,
    out_tups: *mut *mut c_void,
    xmin: *mut u32,
    cmin: *mut u32,
    lazy: *mut CSiftTblBlockRow,
) -> Result<c_int, SiftError> {
    unsafe {
        let gs = &mut *g;
        let sb = vblock / SIFT_SB_PAGES;
        cache_sb_rs(gs, sb)?;
        let mut nout = 0usize;
        for k in 0..gs.cu.len() {
            let n = gs.cu[k].n as usize;
            let first = sift_rs_f1_gscan_block_start(
                opt_slice(
                    gs.cu[k].tid.as_ptr().cast::<CItemPointer>(),
                    (n as u32) as usize,
                ),
                n as u32,
                vblock,
            ) as usize;
            let mut last = first;
            while last < n && gs.cu[k].tid[last].block() == vblock {
                last += 1;
            }
            for j in first..last {
                let tid = gs.cu[k].tid[j];
                if !offmask.is_null() && !sift_col_bit_test(offmask, u32::from(tid.ip_posid) - 1) {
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
                    *lazy.add(nout) = CSiftTblBlockRow {
                        tid,
                        _pad: 0,
                        token: gs.token,
                        pos,
                        xmin: xm_v,
                        cmin: cm_v,
                    };
                    nout += 1;
                    continue;
                }
                if !xmin.is_null() {
                    *xmin.add(nout) = xm_v;
                    *cmin.add(nout) = cm_v;
                }
                let tup = row_tuple_rs(gs, pos, tid)?;
                *out_tups.add(nout) = tup;
                nout += 1;
            }
        }
        Ok(nout as c_int)
    }
}
pub(crate) fn gscan_nav_io_impl(
    g: *mut GscanState,
    op: c_int,
    src: c_int,
    a: u32,
    b: u32,
    rv_out: *mut c_void,
) -> Result<(u32, bool), SiftError> {
    unsafe {
        if op == 4 {
            return Err(raise_pg_err(
                TABLE_ERR_SERIALIZATION_FAILURE,
                &format!("sift_table: the unit {a} of superblock {b} is gone"),
                None,
                Some(
                    "A concurrent merge or defrag replaced the rows it reads: retry the statement.",
                ),
            ));
        }
        let gs = &mut *g;
        match op {
            1 => {
                crate::dml::stor_direct::col_begin_zones(
                    0,
                    gs.sources[src as usize].src,
                    ptr::null_mut(),
                    u64::from(a),
                    u64::from(b),
                )?;
                Ok((0, false))
            }
            2 => {
                let ok = crate::dml::stor_direct::col_next(
                    gs.sources[src as usize].src,
                    (&raw mut gs.unit).cast(),
                )? != 0;
                Ok((if ok { gs.unit.sb } else { 0 }, ok))
            }
            3 => {
                let (lo, mut state) = (u64::from(gs.unit.sb) * SB_KEYS, SIFT_TBL_VER_ALL);
                gs.cur = src as usize;
                gs.rd_unit = -1;
                gs.token = gs.token.wrapping_add(1);
                mcxt_reset(gs.unitcxt.cast())?;
                gs.xm.clear();
                gs.cm.clear();
                gs.usum = CSiftColVerSum::default();
                if sift_col_unit_ref((&raw const gs.unit).cast(), &mut gs.useg, &mut gs.uu) {
                    crate::dml::stor_direct::cseg_ver_sum(
                        gs.useg,
                        (&raw mut gs.usum).cast(),
                        u64::from(gs.uu),
                    )?;
                    state = sift_tbl_ver_state(gs.rel, gs.snapshot, (&raw const gs.usum));
                }
                gs.hidden = state == SIFT_TBL_VER_NONE;
                let ncols: c_int = rd_at(gs.sources[gs.cur].schema, col_off::SCHEMA_NCOLS);
                for c in 0..(ncols.max(0) as usize) {
                    gs.vec[c].n = u32::MAX;
                }
                if gs.hidden {
                    gs.tids.clear();
                    gs.ord.clear();
                    gs.plain = false;
                    return Ok((0, false));
                }
                let old = MemoryContextSwitchTo(gs.unitcxt.cast());
                let sel_res = (|| -> Result<u32, SiftError> {
                    let mut sel = CSiftColSelRaw::default();
                    crate::dml::stor_direct::col_sel_all(
                        (&raw const gs.unit).cast_mut().cast(),
                        (&raw mut sel).cast(),
                    )?;
                    let n = sel.count;
                    gs.tids
                        .resize(n.max(1) as usize, CItemPointerData::new(0, 0));
                    gs.ord.resize(n as usize + SIFT_COL_IDXPAD, 0);
                    crate::dml::stor_direct::col_tids(
                        (&raw const gs.unit).cast_mut().cast(),
                        (&raw const sel).cast_mut().cast(),
                        gs.tids.as_mut_ptr().cast(),
                    )?;
                    sift_col_sel_idx((&raw const sel).cast(), gs.ord.as_mut_ptr());
                    Ok(n)
                })();
                MemoryContextSwitchTo(old);
                let n = sel_res?;
                let tomb = ptr_at(gs.st.cast(), rel_off::TOMB);
                gs.plain = !(sift_tomb_any(tomb.cast(), lo, lo + SB_KEYS - 1))
                    && state == SIFT_TBL_VER_ALL;
                Ok((n, false))
            }
            5 => {
                let i = a as usize;
                let rv = &mut *rv_out.cast::<CSiftTblRowVer>();
                *rv = CSiftTblRowVer {
                    key: sift_key_from_tid(&gs.tids[i]),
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
                        let sbdir: *const u8 = rd_at(gs.useg, col_off::SEG_SBDIR);
                        let nrows: u32 = rd_at(sbdir.add(gs.uu as usize * col_off::SBDIR_ELEM), 4);
                        gs.xm.resize(nrows as usize, 0);
                        gs.cm.resize(nrows as usize, 0);
                        crate::dml::stor_direct::cseg_ver_unit(
                            gs.useg,
                            gs.xm.as_mut_ptr().cast(),
                            gs.cm.as_mut_ptr().cast(),
                            u64::from(gs.uu),
                        )?;
                        crate::dml::stor_direct::cseg_close(gs.useg)?;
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
}
/* ---- Fetch-scan cache (sift_tbl_fetch_trim, group_locate, group_fetch) ---- */
use crate::abi::consts::{SIFT_BUDGET_WORK_MEM, SIFT_TBL_VER_ALL, SIFT_TBL_VER_NONE};
pub(crate) use crate::dml::gscan_fetch::{
    fetch_trim_rs, group_fetch_rs, group_locate_rs, schema_of_rs,
};
