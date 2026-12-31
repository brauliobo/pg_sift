use crate::abi::F1SchemaView;
use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::abi::src::{SiftColSourceC, SiftDirSnapshotC};
use crate::dml::c_prims::{
    CSiftColSelRaw, CSiftColUnitRaw, CSiftColVecRaw, CSiftColVisibility, CSiftTblScanState, box_in_mcxt, dir_off,
    mcxt_create_small, mcxt_delete, mcxt_reset,
};
use crate::dml::core_gscan::{sift_rs_f1_gscan_src_map, sift_rs_f1_gscan_win_bounds};
use crate::dml::core_orch::F1TblRel;
use crate::dml::leaf::{SIFT_COL_IDXPAD, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEG_IMMUTABLE, tid_key};
use crate::dml::mvcc::{CSiftTblRowVer, unit_inserts};
use crate::dml::open_table::F1Table;
use crate::dml::scan::CSiftTblBlockRow;
use crate::dml::scan::exec::filter_page_vers_rs;
use crate::dml::scan::reader::{CItemPointer, sift_rs_f1_gscan_block_start, sift_rs_f1_gscan_win_rows};
use crate::dml::versions::SegmentVersions;
use crate::host::sift_mem_budget_bytes;
use crate::scan::read::ops::sift_col_unit_ref;
use crate::scan::source::ops::sift_col_sel_idx;
use crate::store::types::CSiftSegEntry;
use crate::table::col::api::SiftColSchema;
use crate::table::common::{TABLE_ERR_SERIALIZATION_FAILURE, raise_pg_err, tbl_pg_val, tbl_pg_void};
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_col::host::types::{SiftColSegmentC, SiftColVecC};
use sift_table_f1::mvcc::{VerState, VerSum};
use sift_table_f1::promote_gscan_engine::{F1GScanNav, F1GScanNavHost};
use sift_table_f1::read_plan::find_exception;
const SB_KEYS: u64 = (SIFT_SB_PAGES as u64) << 16;
#[inline]
fn bit_is_set(words: &[u64], i: u32) -> bool {
    let w = (i >> 6) as usize;
    w < words.len() && ((words[w] >> (i & 63)) & 1) != 0
}
#[inline]
fn schema_ncols(schema: &SiftColSchema) -> usize {
    schema.ncols()
}
#[inline]
fn seg_unit_nrows(seg: &SiftColSegmentC, u: u32) -> u32 {
    // SAFETY: `seg` is an open `SiftColSegmentC` with `nsb > u` entries in `sbdir`.
    unsafe { opt_slice(seg.sbdir, seg.nsb as usize)[u as usize].nrows }
}
#[repr(C)]
struct VisArg {
    rel: *mut HostRel,
    ss: CSiftTblScanState,
}
struct GroupSrc<'a> {
    src: *mut SiftColSourceC,
    schema: F1SchemaView<'a>,
    leaf: Vec<c_int>,
    exc: c_int,
}
pub(crate) struct UnitTids {
    src: usize,
    ordinal: u32,
    n: u32,
    tid: Vec<CItemPointerData>,
    ord: Vec<u32>,
    ix: *mut crate::scan::read::SiftColUnitIndexC,
    live: Vec<u64>,
    pub(crate) xmin: Vec<u32>,
    pub(crate) cmin: Vec<u32>,
}
pub(crate) struct GscanState<'a> {
    rel: &'a HostRel,
    st: &'a F1TblRel,
    desc: &'a PgTupleDesc,
    snapshot: Option<&'a HostSnap>,
    cxt: &'a HostMemCtx,
    rowcxt: &'a HostMemCtx,
    unitcxt: &'a HostMemCtx,
    wincxt: &'a HostMemCtx,
    nav: F1GScanNav,
    _vis_arg: Box<VisArg>,
    sources: Vec<GroupSrc<'a>>,
    cur: usize,
    unit: CSiftColUnitRaw,
    vec: Vec<CSiftColVecRaw>,
    vwin: Vec<bool>,
    pub(crate) token: u32,
    win_token: u32,
    win_lo: u32,
    win_n: u32,
    win_rows: u32,
    natts: usize,
    values: Vec<u64>,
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
    want: Option<Vec<bool>>,
    tids: Vec<CItemPointerData>,
    ord: Vec<u32>,
    useg: *mut SiftColSegmentC,
    uu: u32,
    usum: VerSum,
    xm: Vec<u32>,
    cm: Vec<u32>,
}
unsafe extern "C" fn gscan_vis_sb(arg: *mut c_void, sb: u32, pm: *mut u64) {
    // SAFETY: column source passes back `VisArg` and `SIFT_PAGEMASK_WORDS` words.
    unsafe {
        let v = &*arg.cast::<VisArg>();
        tbl_pg_void(v.rel, || {
            let (table, versions) = (
                F1Table::with_state(&*v.rel, F1TblRel::from_host(v.ss.st.cast())),
                &*v.ss.vers.cast::<SegmentVersions<'_>>(),
            );
            let pl = sb_is_plain(table, versions, v.ss.snapshot.as_ref(), sb)?;
            opt_slice_mut(pm, SIFT_PAGEMASK_WORDS).fill(if pl { u64::MAX } else { 0 });
            Ok(())
        });
    }
}
/// Whether the snapshot sees every row of a superblock.
pub(crate) fn sb_is_plain(
    mut table: F1Table<'_>,
    versions: &SegmentVersions<'_>,
    snap: Option<&HostSnap>,
    sb: u32,
) -> Result<bool, SiftError> {
    let lo = u64::from(sb) * SB_KEYS;
    Ok(!table.log().any(lo, lo + SB_KEYS - 1)? && versions.superblock_state(snap, sb)? == VerState::All)
}
unsafe extern "C" fn gscan_vis_pg(arg: *mut c_void, blk: u32, om: *mut u64) -> c_int {
    // SAFETY: column source passes back `VisArg` and `SIFT_OFFMASK_WORDS` words.
    unsafe {
        let v = &*arg.cast::<VisArg>();
        tbl_pg_val(v.rel, || filter_page_vers_rs(&*v.rel, &v.ss, blk, &mut *om.cast(), false))
    }
}
fn ensure_window_rs(g: &mut GscanState<'_>, pos: u32, col: usize) -> Result<u32, SiftError> {
    let windowed = if g.vec[col].n == u32::MAX {
        crate::dml::stor_direct::col_leaf_windowed(col as i64, (&raw const g.unit).cast())? != 0
    } else {
        g.vwin[col]
    };
    if windowed && (g.win_token != g.token || pos.wrapping_sub(g.win_lo) >= g.win_n) {
        mcxt_reset(Some(g.wincxt))?;
        let ncols = g.sources[g.cur].schema.cols().len();
        for c in 0..ncols {
            if g.vwin[c] {
                g.vec[c].n = u32::MAX;
                g.vwin[c] = false;
            }
        }
        sift_rs_f1_gscan_win_bounds(pos, g.win_rows, g.unit.nrows, &mut g.win_lo, &mut g.win_n);
        g.win_token = g.token;
    }
    if g.vec[col].n == u32::MAX {
        let mut rd = CSiftColVecRaw::default();
        if windowed {
            crate::dml::stor_direct::col_read_rows(
                col as i64,
                (&raw const g.unit).cast(),
                (&raw mut rd).cast(),
                g.wincxt.as_ptr().cast(),
                u64::from(g.win_lo),
                u64::from(g.win_n),
            )?;
        } else {
            // SAFETY: `g.unitcxt` is owned by `g` and outlives this call.
            let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(g.unitcxt.as_ptr()) };
            let r = crate::dml::stor_direct::col_read(
                col as i64,
                (&raw const g.unit).cast(),
                ptr::null(),
                (&raw mut rd).cast(),
            );
            drop(_old_mcxt);
            r?;
        }
        g.vec[col] = rd;
        g.vwin[col] = windowed;
    }
    Ok(if windowed { pos - g.win_lo } else { pos })
}
fn fill_attr_rs(g: &mut GscanState<'_>, pos: u32, a: usize) -> Result<(u64, bool), SiftError> {
    let ai = crate::table::f2::leaf_fast::tuple_attr(a as i64, ptr::from_ref(g.desc).cast_mut())?;
    if ai.dropped != 0 {
        return Ok((0, true));
    }
    let leaf = g.sources[g.cur].leaf[a];
    if leaf < 0 {
        let m = crate::table::f2::pg::missing_attr(ptr::from_ref(g.desc).cast_mut(), a as i32)?;
        return Ok((m.datum as u64, m.is_null));
    }
    let leaf_u = leaf as usize;
    let at = ensure_window_rs(g, pos, leaf_u)?;
    // SAFETY: `g.vec[leaf_u]` holds a decoded `SiftColVecC` for the current unit window.
    let vec_c = unsafe { &*(&raw const g.vec[leaf_u]).cast::<SiftColVecC>() };
    let nwords = ((at as usize) >> 6) + 1;
    // SAFETY: `vec_c.nulls` and `vec_c.ovf` are null or cover at least `at + 1` rows.
    let is_null = !vec_c.nulls.is_null() && bit_is_set(unsafe { opt_slice(vec_c.nulls, nwords) }, at);
    if is_null {
        let is_ovf = !vec_c.ovf.is_null() && bit_is_set(unsafe { opt_slice(vec_c.ovf, nwords) }, at);
        if is_ovf {
            let exc = g.sources[g.cur].exc as usize;
            let eat = ensure_window_rs(g, pos, exc)? as usize;
            // SAFETY: `g.vec[exc]` is a decoded var-length `SiftColVecC` covering `eat`.
            let row = unsafe {
                let ev = &*(&raw const g.vec[exc]).cast::<SiftColVecC>();
                let voff_sl = opt_slice(ev.voff, eat + 2);
                let (off0, off1) = (voff_sl[eat], voff_sl[eat + 1]);
                let base: *const u8 = ev.vbytes.cast::<u8>().add(off0 as usize);
                opt_slice(base, off1.saturating_sub(off0) as usize)
            };
            if let Some(image) = find_exception(row, a as c_int) {
                let d = crate::dml::datum_io::image_datum_rs(ai.byval != 0, ai.length as i16, image)?;
                return Ok((d, false));
            }
        }
        return Ok((0, true));
    }
    let (def, desc) = (&g.sources[g.cur].schema.cols()[leaf_u], g.desc);
    let d = crate::dml::datum_io::value_out_rs(desc, a as c_int, def, vec_c, at)?;
    Ok((d, false))
}
pub(crate) fn row_tuple_rs(
    g: &mut GscanState<'_>,
    pos: u32,
    tid: CItemPointerData,
) -> Result<crate::dml::heap_tuple::HeapTuple, SiftError> {
    // SAFETY: `g.rowcxt` is owned by `g`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(g.rowcxt.as_ptr()) };
    let fill_res = (|| -> Result<(), SiftError> {
        for a in 1..=g.natts {
            let (val, isn) = fill_attr_rs(g, pos, a)?;
            g.values[a - 1] = val;
            g.isnull[a - 1] = isn;
        }
        Ok(())
    })();
    drop(_old_mcxt);
    fill_res?;
    let relid = tbl_q(Q_REL_OID, g.rel.as_ptr().cast(), ptr::null(), 0);
    let tup = crate::table::f2::tuple::form_index_tuple(
        ptr::from_ref(g.desc).cast_mut(),
        g.values.as_mut_ptr().cast(),
        g.isnull.as_mut_ptr().cast(),
        tid,
        relid as u32,
    )?;
    mcxt_reset(Some(g.rowcxt))?;
    // SAFETY: `form_index_tuple` returns a newly palloc'd `HeapTuple`.
    unsafe { crate::dml::heap_tuple::HeapTuple::from_raw(tup) }
}
fn cache_sb_rs(g: &mut GscanState<'_>, sb: u32) -> Result<(), SiftError> {
    if g.cache_sb == sb {
        return Ok(());
    }
    g.cu.clear();
    g.cache_sb = u32::MAX;
    // SAFETY: `g.cxt` is owned by `g`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(g.cxt.as_ptr()) };
    let res = (|| -> Result<(), SiftError> {
        for s in 0..g.sources.len() {
            let src = g.sources[s].src;
            let mut unit = CSiftColUnitRaw::default();
            let (mut sel, mut ordinal) = (CSiftColSelRaw::default(), 0u32);
            crate::dml::stor_direct::col_begin_zones(0, src, ptr::null_mut(), u64::from(sb), u64::from(sb + 1))?;
            while crate::dml::stor_direct::col_next(src, (&raw mut unit).cast())? != 0 {
                crate::dml::stor_direct::col_sel_all((&raw const unit).cast(), (&raw mut sel).cast())?;
                let n = sel.count;
                let ix = if g.point {
                    crate::dml::stor_direct::col_unit_index((&raw const unit).cast())?
                } else {
                    ptr::null_mut()
                };
                let (mut tid, mut ord, mut live) = (Vec::new(), Vec::new(), Vec::new());
                if !ix.is_null() {
                    let nw = sel.nwords as usize;
                    // SAFETY: `sel.bits` holds `nw` live-row bitmap words for this unit.
                    live.extend_from_slice(unsafe { opt_slice(sel.bits, nw) });
                } else {
                    tid.resize(n.max(1) as usize, CItemPointerData::new(0, 0));
                    ord.resize(n as usize + SIFT_COL_IDXPAD, 0);
                    crate::dml::stor_direct::col_tids(
                        (&raw const unit).cast(),
                        (&raw const sel).cast(),
                        tid.as_mut_ptr().cast(),
                    )?;
                    // SAFETY: `ord` has room for `n + SIFT_COL_IDXPAD` ordinals.
                    unsafe { sift_col_sel_idx((&raw const sel).cast(), ord.as_mut_ptr()) };
                }
                let (mut xmin, mut cmin) = (Vec::new(), Vec::new());
                let (mut seg, mut useg) = (ptr::null_mut(), 0u32);
                // SAFETY: `unit` was populated by `col_next`.
                if unsafe { sift_col_unit_ref((&raw const unit).cast(), &mut seg, &mut useg) } {
                    if crate::dml::stor_direct::cseg_ver_sum(seg, useg)?.any {
                        // SAFETY: `seg` is open until `cseg_close` below.
                        let nrows = seg_unit_nrows(unsafe { &*seg }, useg) as usize;
                        xmin.resize(nrows, 0);
                        cmin.resize(nrows, 0);
                        crate::dml::stor_direct::cseg_ver_unit(
                            seg,
                            xmin.as_mut_ptr().cast(),
                            cmin.as_mut_ptr().cast(),
                            u64::from(useg),
                        )?;
                        crate::dml::stor_direct::cseg_close(seg)?;
                    }
                }
                g.cu.push(UnitTids { src: s, ordinal, n, tid, ord, ix, live, xmin, cmin });
                ordinal += 1;
            }
        }
        Ok(())
    })();
    drop(_old_mcxt);
    res?;
    g.cache_sb = sb;
    g.serial += 1;
    Ok(())
}
pub(crate) fn unit_load_rs(g: &mut GscanState<'_>, k: usize, sb: u32) -> Result<(), SiftError> {
    if g.rd_unit == k as c_int && g.rd_serial == g.serial {
        return Ok(());
    }
    let (src_idx, ordinal) = (g.cu[k].src, g.cu[k].ordinal);
    g.rd_unit = -1;
    g.token = g.token.wrapping_add(1);
    g.cur = src_idx;
    let src = g.sources[src_idx].src;
    crate::dml::stor_direct::col_begin_zones(0, src, ptr::null_mut(), u64::from(sb), u64::from(sb + 1))?;
    for _ in 0..=ordinal {
        if crate::dml::stor_direct::col_next(src, (&raw mut g.unit).cast())? == 0 {
            return Err(unit_gone(ordinal, sb));
        }
    }
    mcxt_reset(Some(g.unitcxt))?;
    g.forget_columns();
    g.rd_unit = k as c_int;
    g.rd_serial = g.serial;
    Ok(())
}
pub(crate) fn find_tid_rs(g: &mut GscanState<'_>, tid: CItemPointerData) -> Result<Option<(usize, u32)>, SiftError> {
    let vb = tid.block();
    let sb = vb / SIFT_SB_PAGES;
    cache_sb_rs(g, sb)?;
    for (k, u) in g.cu.iter().enumerate() {
        if !u.ix.is_null() {
            let pos = crate::dml::stor_direct::col_unit_index_find(u.ix, u64::from(sb), tid_key(tid))? as u32;
            if pos != u32::MAX && bit_is_set(&u.live, pos) {
                return Ok(Some((k, pos)));
            }
            continue;
        }
        let ptr: *const CItemPointer = u.tid.as_ptr().cast();
        // SAFETY: `CItemPointer` and `CItemPointerData` have identical layout and `u.n <= u.tid.len()`.
        let start = sift_rs_f1_gscan_block_start(unsafe { opt_slice(ptr, u.n as usize) }, u.n, vb);
        for j in start as usize..u.n as usize {
            if u.tid[j].block() != vb {
                break;
            }
            if u.tid[j].ip_posid == tid.ip_posid {
                return Ok(Some((k, u.ord[j])));
            }
        }
    }
    Ok(None)
}
/* ---- Public Rust API for F1 scan/core/slot modules ---- */
/// # Safety
/// The backend must keep the relation, descriptor, snapshot and table state live
/// through the last slot read. The directory includes its trailing segment entries.
pub(crate) unsafe fn gscan_begin_rs(
    rel: &HostRel,
    desc: &PgTupleDesc,
    st: &F1TblRel,
    dir: &SiftDirSnapshotC,
    snapshot: Option<&HostSnap>,
    fetch_sb: u32,
) -> Result<ScanOwner, SiftError> {
    let rel_ptr = rel.as_ptr();
    let desc_ptr = ptr::from_ref(desc).cast_mut();
    let st_raw = st.as_host();
    let snap_ptr = snapshot.map_or(ptr::null_mut(), HostSnap::as_ptr);
    let point = fetch_sb != u32::MAX;
    let cxt = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
    // SAFETY: `cxt` is newly allocated and owned by the new `GscanState`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cxt.cast()) };
    let res = (|| -> Result<ScanOwner, SiftError> {
        let dir_ptr = ptr::from_ref(dir);
        // SAFETY: `dir_ptr` is a live `SiftDirSnapshotC` followed by `nsegs` `CSiftSegEntry` items.
        let (dir_ref, segs_sl) = unsafe {
            let segs: *const CSiftSegEntry = dir_ptr.add(1).cast();
            (dir, opt_slice(segs, dir.nsegs.max(0) as usize))
        };
        let own: *mut SiftDirSnapshotC = if point {
            let n = segs_sl
                .iter()
                .filter(|s| s.kind == SIFT_SEG_IMMUTABLE && s.sb_lo <= fetch_sb && s.sb_hi >= fetch_sb)
                .count();
            let d = crate::dml::stor_direct::alloc_directory(n as i64)?.cast::<SiftDirSnapshotC>();
            // SAFETY: `d` was allocated for `SiftDirSnapshotC` + `n` `CSiftSegEntry` items.
            unsafe {
                let dst_hdr: *mut u8 = d.cast();
                let src_hdr: *const u8 = dir_ptr.cast();
                opt_slice_mut(dst_hdr, dir_off::SEGS).copy_from_slice(opt_slice(src_hdr, dir_off::SEGS));
                let out_segs: *mut CSiftSegEntry = d.add(1).cast();
                let out_sl = opt_slice_mut(out_segs, n);
                let mut out_n = 0usize;
                for s in segs_sl {
                    if s.kind == SIFT_SEG_IMMUTABLE && s.sb_lo <= fetch_sb && s.sb_hi >= fetch_sb {
                        out_sl[out_n] = *s;
                        out_n += 1;
                    }
                }
                (*d).nsegs = out_n as c_int;
            }
            d
        } else {
            crate::table::f2::pg::dir_copy(dir_ptr.cast::<sift_abi::handles::SiftDirSnapshot>().cast_mut())?.cast()
        };
        // SAFETY: `own` is a live `SiftDirSnapshotC` and `cxt` is the live `GscanState` context.
        let (own_segs, vers) = unsafe {
            let own_ref = &*own;
            (crate::dml::seg_maint::segs_of(own_ref), SegmentVersions::build(rel, st, own_ref, &*cxt.cast())?.cast())
        };
        let mut vis_arg = Box::new(VisArg {
            rel: rel_ptr,
            ss: CSiftTblScanState {
                st: st_raw.cast(),
                wbuf: ptr::null_mut(),
                nwbuf: 0,
                _pad: 0,
                vers,
                snapshot: snap_ptr,
            },
        });
        let vis = CSiftColVisibility {
            sb: gscan_vis_sb,
            page: gscan_vis_pg,
            rows: ptr::null(),
            arg: (&raw mut *vis_arg).cast(),
            stream: ptr::null(),
        };
        // SAFETY: `cxt` is the owning context of this `GscanState`.
        let small = |name| unsafe { mcxt_create_small(cxt.cast(), name) };
        let rowcxt = small(c"sift_table group row")?;
        let unitcxt = crate::table::f2::pg::alloc_context(cxt, !point)?.cast::<HostMemCtx>();
        let wincxt =
            if point { small(c"sift_table group window")? } else { crate::table::f2::pg::window_context(cxt)?.cast() };
        let natts = crate::table::f2::leaf_fast::natts(desc_ptr)? as usize;
        let win_rows =
            sift_rs_f1_gscan_win_rows(point, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1) as u64, natts as c_int);
        let mut schemas: Vec<&SiftColSchema> = Vec::new();
        let mut layouts: Vec<*const c_void> = vec![ptr::null(); own_segs.len().max(1)];
        let mut ncols = 0usize;
        for (i, s) in own_segs.iter().enumerate() {
            if s.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let sc_ref = schema_of_rs(rel, st, s)?;
            let sc: *const SiftColSchema = sc_ref;
            layouts[i] = sc.cast();
            if !schemas.iter().any(|other| ptr::eq(*other, sc_ref)) {
                schemas.push(sc_ref);
            }
            ncols = ncols.max(schema_ncols(sc_ref));
        }
        let sbs = (dir_ref.meta[5] / u64::from(SIFT_SB_PAGES) + 1) as u32;
        let mut sources = Vec::with_capacity(schemas.len());
        for &sc in &schemas {
            let src = crate::dml::stor_direct::col_open_table(
                rel_ptr,
                ptr::from_ref(sc).cast(),
                own.cast(),
                layouts.as_mut_ptr().cast(),
                (&raw const vis).cast(),
                cxt.cast(),
                u64::from(sbs),
            )?;
            // SAFETY: `sc` is a live `SiftColSchema`.
            let sv = unsafe { F1SchemaView::from_ref(sc) };
            let cols = sv.cols();
            let atts: Vec<c_int> = cols.iter().map(|d| i32::from(d.attno)).collect();
            // SAFETY: `d.path` is null or a valid C string in `sc`.
            let hp: Vec<bool> = cols.iter().map(|d| !d.path.is_null() && unsafe { *d.path != 0 }).collect();
            let mut leaf = vec![-1; natts + 1];
            let exc = sift_rs_f1_gscan_src_map(natts as c_int, &atts, &hp, cols.len() as c_int, &mut leaf);
            sources.push(GroupSrc { src, schema: sv, leaf, exc });
        }
        let nav = F1GScanNav::new(sources.len() as c_int);
        // SAFETY: these contexts were just created for the scan and are deleted together.
        let (cxt, rowcxt, unitcxt, wincxt) = unsafe { (&*cxt.cast::<HostMemCtx>(), &*rowcxt, &*unitcxt, &*wincxt) };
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
            want: None,
            tids: Vec::new(),
            ord: Vec::new(),
            useg: ptr::null_mut(),
            uu: 0,
            usum: VerSum::default(),
            xm: Vec::new(),
            cm: Vec::new(),
        };
        // SAFETY: the new context owns the scan until the owner and its last slot release it.
        let raw = box_in_mcxt(Some(cxt), gs)?;
        ptr::NonNull::new(raw.cast()).map(ScanOwner).ok_or_else(|| SiftError::invariant("missing group scan"))
    })();
    drop(_old_mcxt);
    res
}
impl GscanState<'_> {
    pub(crate) fn memory_bytes(&self) -> u64 {
        // SAFETY: `self.cxt` is a live memory context and each `s.src` is a live column source.
        unsafe {
            let mut total = crate::dml::c_prims::MemoryContextMemAllocated(self.cxt.as_ptr(), true) as u64;
            for s in &self.sources {
                total += crate::scan::source::ops::sift_col_unit_bytes(s.src) as u64;
            }
            total
        }
    }
    pub(crate) fn context(&self) -> &HostMemCtx {
        self.cxt
    }
}
pub(crate) fn gscan_park_rs(gs: &GscanState<'_>) -> Result<(), SiftError> {
    for s in &gs.sources {
        crate::dml::stor_direct::col_close(s.src)?;
    }
    Ok(())
}
// The memory context owns the allocation. Only its owner and slot pins can borrow it.
enum ScanStorage {}
/// The only scan or cache entry allowed to end this context-owned scan.
#[repr(transparent)]
pub(crate) struct ScanOwner(ptr::NonNull<ScanStorage>);
impl ScanOwner {
    pub(crate) fn get(&self) -> &GscanState<'_> {
        // SAFETY: end consumes the owner before deleting its context.
        unsafe { self.0.cast::<GscanState<'_>>().as_ref() }
    }
    pub(crate) fn get_mut(&mut self) -> &mut GscanState<'_> {
        // SAFETY: the backend serializes owner access and lazy slot reads.
        unsafe { self.0.cast::<GscanState<'_>>().as_mut() }
    }
    pub(crate) fn end(mut self) -> Result<Option<Self>, SiftError> {
        let gs = self.get_mut();
        gscan_park_rs(gs)?;
        gs.ended = true;
        if gs.refs != 0 {
            return Ok(Some(self));
        }
        // SAFETY: no slot or owner can borrow the scan again.
        unsafe { mcxt_delete(gs.cxt.as_ptr())? };
        Ok(None)
    }
}
/// One reference held between storing a lazy row and clearing its slot.
#[repr(transparent)]
pub(crate) struct ScanPin(ptr::NonNull<ScanStorage>);
impl ScanOwner {
    pub(crate) fn pin(&mut self) -> ScanPin {
        self.get_mut().refs += 1;
        ScanPin(self.0)
    }
}
impl Drop for ScanPin {
    fn drop(&mut self) {
        // SAFETY: the slot keeps this scan live. The cache sweeps its own retired scans.
        let gs = unsafe { self.0.cast::<GscanState<'_>>().as_mut() };
        gs.refs -= 1;
        if gs.refs == 0 && gs.ended && !gs.cached {
            // SAFETY: this was the last slot and the owner has already ended the scan.
            let _ = unsafe { mcxt_delete(gs.cxt.as_ptr()) };
        }
    }
}
pub(crate) fn gscan_range_rs(gs: &mut GscanState<'_>, sb_lo: u32, sb_hi: u32) {
    gs.rd_unit = -1;
    gs.nav.set_range(sb_lo, sb_hi);
}
pub(crate) fn gscan_plain_rs(gs: &GscanState<'_>) -> bool {
    gs.plain
}
pub(crate) fn gscan_want_rs(
    gs: &mut GscanState<'_>,
    want: Option<&sift_pg_sys::pg::Bitmapset>,
) -> Result<(), SiftError> {
    gs.want = want
        .map(|attrs| {
            let raw = ptr::from_ref(attrs).cast_mut().cast();
            (1..=gs.natts)
                .map(|col| crate::table::f2::leaf_fast::attr_member(col as i64, raw).map(|v| v != 0))
                .collect::<Result<Vec<_>, SiftError>>()
        })
        .transpose()?;
    Ok(())
}
pub(crate) fn gscan_cursor_rs(gs: &GscanState<'_>) -> (u32, CItemPointerData, u32) {
    let idx = gs.nav.last_row_idx() as usize;
    (gs.token, gs.tids[idx], gs.ord[idx])
}
pub(crate) fn gscan_tuple_rs(gs: &mut GscanState<'_>) -> Result<crate::dml::heap_tuple::HeapTuple, SiftError> {
    let idx = gs.nav.last_row_idx() as usize;
    let (pos, tid) = (gs.ord[idx], gs.tids[idx]);
    row_tuple_rs(gs, pos, tid)
}
pub(crate) fn gscan_fill_rs(
    pin: &mut ScanPin,
    token: u32,
    pos: u32,
    from: c_int,
    to: c_int,
    vals_sl: &mut [u64],
    isn_sl: &mut [bool],
) -> Result<bool, SiftError> {
    // SAFETY: the slot pin keeps the scan live during this backend call.
    let gs = unsafe { pin.0.cast::<GscanState<'_>>().as_mut() };
    if gs.token != token {
        return Ok(false);
    }
    let res = (|| -> Result<(), SiftError> {
        for col in (from + 1)..=to {
            let need = gs.want.as_ref().is_none_or(|attrs| attrs[(col - 1) as usize]);
            let (v, nl) = if need { fill_attr_rs(gs, pos, col as usize)? } else { (0, true) };
            vals_sl[(col - 1) as usize] = v;
            isn_sl[(col - 1) as usize] = nl;
        }
        Ok(())
    })();
    if gs.point {
        let _ = gscan_park_rs(gs);
    }
    res?;
    Ok(true)
}
pub(crate) fn gscan_block_rs(
    gs: &mut GscanState<'_>,
    vblock: u32,
    offmask: Option<&[u64]>,
    mut out_tups: Option<&mut Vec<crate::dml::heap_tuple::HeapTuple>>,
    mut xmin: Option<&mut [u32]>,
    mut cmin: Option<&mut [u32]>,
    mut lazy: Option<&mut [CSiftTblBlockRow]>,
) -> Result<c_int, SiftError> {
    let sb = vblock / SIFT_SB_PAGES;
    cache_sb_rs(gs, sb)?;
    let mut nout = 0usize;
    for k in 0..gs.cu.len() {
        let n = gs.cu[k].n as usize;
        let ptr: *const CItemPointer = gs.cu[k].tid.as_ptr().cast();
        // SAFETY: `CItemPointer` and `CItemPointerData` have identical layout.
        let first = sift_rs_f1_gscan_block_start(unsafe { opt_slice(ptr, n) }, n as u32, vblock) as usize;
        let last = first + gs.cu[k].tid[first..n].iter().take_while(|t| t.block() == vblock).count();
        for j in first..last {
            let tid = gs.cu[k].tid[j];
            if offmask.is_some_and(|m| !bit_is_set(m, u32::from(tid.ip_posid) - 1)) {
                continue;
            }
            unit_load_rs(gs, k, sb)?;
            let pos = gs.cu[k].ord[j];
            let (xm_v, cm_v) = if !gs.cu[k].xmin.is_empty() {
                (gs.cu[k].xmin[pos as usize], gs.cu[k].cmin[pos as usize])
            } else {
                (0, 0)
            };
            if let Some(lazy_sl) = lazy.as_deref_mut() {
                lazy_sl[nout] = CSiftTblBlockRow { tid, _pad: 0, token: gs.token, pos, xmin: xm_v, cmin: cm_v };
                nout += 1;
                continue;
            }
            if let (Some(xm_sl), Some(cm_sl)) = (xmin.as_deref_mut(), cmin.as_deref_mut()) {
                xm_sl[nout] = xm_v;
                cm_sl[nout] = cm_v;
            }
            let tup = row_tuple_rs(gs, pos, tid)?;
            if let Some(tups_vec) = out_tups.as_deref_mut() {
                tups_vec.push(tup);
            }
            nout += 1;
        }
    }
    Ok(nout as c_int)
}
fn unit_gone(ordinal: u32, sb: u32) -> SiftError {
    raise_pg_err(
        TABLE_ERR_SERIALIZATION_FAILURE,
        &format!("sift_table: the unit {ordinal} of superblock {sb} is gone"),
        None,
        Some("A concurrent merge or defrag replaced the rows it reads: retry the statement."),
    )
}
impl GscanState<'_> {
    fn navigate<T>(
        &mut self,
        step: impl FnOnce(&mut F1GScanNav, &mut Self) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let mut nav = core::mem::replace(&mut self.nav, F1GScanNav::new(0));
        let res = step(&mut nav, self);
        self.nav = nav;
        res
    }
    pub(crate) fn seek_end(&mut self) -> Result<(), SiftError> {
        self.navigate(F1GScanNav::seek_end)
    }
    pub(crate) fn step(&mut self, forward: bool) -> Result<Option<CSiftTblRowVer>, SiftError> {
        if forward { self.navigate(F1GScanNav::step_next) } else { self.navigate(F1GScanNav::step_prev) }
    }
    fn forget_columns(&mut self) {
        let ncols = self.sources[self.cur].schema.cols().len();
        for v in &mut self.vec[..ncols] {
            v.n = u32::MAX;
        }
    }
    fn select_unit(&mut self) -> Result<u32, SiftError> {
        // SAFETY: `self.unitcxt` is owned by `self`.
        let _cxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.unitcxt.as_ptr()) };
        let mut sel = CSiftColSelRaw::default();
        crate::dml::stor_direct::col_sel_all((&raw const self.unit).cast(), (&raw mut sel).cast())?;
        self.tids.resize(sel.count.max(1) as usize, CItemPointerData::new(0, 0));
        self.ord.resize(sel.count as usize + SIFT_COL_IDXPAD, 0);
        crate::dml::stor_direct::col_tids(
            (&raw const self.unit).cast(),
            (&raw const sel).cast(),
            self.tids.as_mut_ptr().cast(),
        )?;
        // SAFETY: `self.ord` has room for `sel.count + SIFT_COL_IDXPAD` ordinals.
        unsafe { sift_col_sel_idx((&raw const sel).cast(), self.ord.as_mut_ptr()) };
        Ok(sel.count)
    }
    fn load_versions(&mut self) -> Result<(), SiftError> {
        // SAFETY: `self.useg` is open until `cseg_close` below.
        let nrows = seg_unit_nrows(unsafe { &*self.useg }, self.uu) as usize;
        self.xm.resize(nrows, 0);
        self.cm.resize(nrows, 0);
        crate::dml::stor_direct::cseg_ver_unit(
            self.useg,
            self.xm.as_mut_ptr().cast(),
            self.cm.as_mut_ptr().cast(),
            u64::from(self.uu),
        )?;
        crate::dml::stor_direct::cseg_close(self.useg)
    }
}
impl F1GScanNavHost for GscanState<'_> {
    type Err = SiftError;
    type Row = CSiftTblRowVer;
    fn col_begin(&mut self, src: i32, sb_lo: u32, sb_hi: u32) -> Result<(), SiftError> {
        let src = self.sources[src as usize].src;
        crate::dml::stor_direct::col_begin_zones(0, src, ptr::null_mut(), u64::from(sb_lo), u64::from(sb_hi))
    }
    fn col_next(&mut self, src: i32) -> Result<Option<u32>, SiftError> {
        let more = crate::dml::stor_direct::col_next(self.sources[src as usize].src, (&raw mut self.unit).cast())? != 0;
        Ok(more.then_some(self.unit.sb))
    }
    fn unit_start(&mut self, src: i32) -> Result<u32, SiftError> {
        self.cur = src as usize;
        self.rd_unit = -1;
        self.token = self.token.wrapping_add(1);
        mcxt_reset(Some(self.unitcxt))?;
        self.xm.clear();
        self.cm.clear();
        self.usum = VerSum::default();
        let mut state = VerState::All;
        // SAFETY: `self.unit` was populated by `col_next`.
        if unsafe { sift_col_unit_ref((&raw const self.unit).cast(), &mut self.useg, &mut self.uu) } {
            self.usum = crate::dml::stor_direct::cseg_ver_sum(self.useg, self.uu)?;
            state = unit_inserts(self.rel, self.snapshot, &self.usum)?;
        }
        self.hidden = state == VerState::None;
        self.forget_columns();
        if self.hidden {
            self.tids.clear();
            self.ord.clear();
            self.plain = false;
            return Ok(0);
        }
        let n = self.select_unit()?;
        let lo = u64::from(self.unit.sb) * SB_KEYS;
        let deleted = F1Table::with_state(self.rel, self.st).log().any(lo, lo + SB_KEYS - 1)?;
        self.plain = !deleted && state == VerState::All;
        Ok(n)
    }
    fn unit_gone_err(&mut self, ordinal: u32, sb: u32) -> SiftError {
        unit_gone(ordinal, sb)
    }
    fn read_row(&mut self, idx: u32) -> Result<CSiftTblRowVer, SiftError> {
        let i = idx as usize;
        let mut row = CSiftTblRowVer { key: tid_key(self.tids[i]), ..Default::default() };
        if self.usum.any && !self.plain {
            if self.xm.is_empty() {
                self.load_versions()?;
            }
            let at = self.ord[i] as usize;
            (row.xmin, row.cmin) = (self.xm[at], self.cm[at]);
        }
        Ok(row)
    }
}
/* ---- Fetch-scan cache (sift_tbl_fetch_trim, group_locate, group_fetch) ---- */
pub(crate) use crate::dml::gscan_fetch::{fetch_trim_rs, group_fetch_rs, group_locate_rs, schema_of_rs};
