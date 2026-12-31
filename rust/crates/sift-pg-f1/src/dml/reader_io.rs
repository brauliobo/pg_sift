use crate::abi::F1SchemaView;
use crate::abi::consts::{MAX_ALLOC_SIZE, SCV_CODE, SCV_I32, SCV_I64, SIFT_PAGEMASK_WORDS};
use crate::abi::ws::{SiftSrcBufC, SiftSrcDictC, SiftSrcLeafBufC, SiftSrcSelC, SiftSrcUnitC, SiftSrcVecC};
use crate::core::store_card::SiftSrcStatsC;
use crate::dml::aux_bulk::path_stats_rs;
use crate::dml::c_prims::{CSiftColVecRaw, col_off, mcxt_create_default, mcxt_reset};
use crate::dml::core::{load_wbuf_rs, refresh};
use crate::dml::core_orch::tbl_rel;
use crate::dml::gscan_exec::sb_is_plain;
use crate::dml::leaf::{SIFT_COL_MAX_COLS, SIFT_SB_PAGES, SIFT_SRC_CAL, SIFT_SRC_PAD};
use crate::dml::open_table::F1Table;
use crate::dml::reader_exec::{Reader, SiftF1TblRs, TblPartRs};
use crate::dml::scan::exec::filter_page_vers_rs;
use crate::dml::seg_layout::{layout_of_rs, pagg_spec};
use crate::dml::versions::SegmentVersions;
use crate::pagg::reader_preagg::sift_src_preagg_spec;
use crate::pagg::types::SiftCPaggSpecC;
use crate::scan::unit::seg::sift_col_unit_stored;
use crate::store::pages::f1_pages;
use crate::store_run::sel::{sift_src_vtype_size, sift_srcsel_rows_left};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::ktab::sift_ktab_spec;
use crate::table::common::{cstr_str, pg_alloc_in, tbl_pg_val, tbl_pg_void};
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::HostRel;
use sift_abi::handles::{
    SiftAggGranCounts, SiftCHeadEnt, SiftColValue, SiftFilter, SiftSrcHist, SiftSrcLayout, SiftSrcPreagg,
    SiftSrcPresence, SiftSrcPrune, SiftSrcRollup, SiftSrcRollupNeed, SiftSrcStats, SiftSrcUnit, SiftSrcUnitAgg,
};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{SiftColSegmentC, SiftColVecC};
use sift_table_f1::read_plan::{WideDict, exact_share};
#[inline]
fn bit_is_set(words: &[u64], i: u32) -> bool {
    let w = (i >> 6) as usize;
    w < words.len() && ((words[w] >> (i & 63)) & 1) != 0
}
pub(crate) unsafe extern "C" fn rdr_vis_sb_cb(arg: *mut c_void, sb: u32, pm: *mut u64) {
    // SAFETY: column source passes back `SiftF1TblRs` and `SIFT_PAGEMASK_WORDS` words.
    unsafe {
        let t = &*arg.cast::<Reader<'_>>();
        tbl_pg_void(t.rel.as_ptr(), || {
            let (table, versions) = (F1Table::with_state(t.rel, t.st), &*t.ss.vers.cast::<SegmentVersions<'_>>());
            let pl = (sb < t.wbuf_lo || sb > t.wbuf_hi) && sb_is_plain(table, versions, t.ss.snapshot.as_ref(), sb)?;
            opt_slice_mut(pm, SIFT_PAGEMASK_WORDS).fill(if pl { u64::MAX } else { 0 });
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn rdr_vis_pg_cb(arg: *mut c_void, blk: u32, om: *mut u64) -> c_int {
    // SAFETY: `arg` is a live `SiftF1TblRs` and `om` points to `SIFT_OFFMASK_WORDS` words.
    unsafe {
        let t = &*arg.cast::<Reader<'_>>();
        tbl_pg_val(t.rel.as_ptr(), || filter_page_vers_rs(t.rel, &t.ss, blk, &mut *om.cast(), false))
    }
}
#[inline]
fn column_def<'a>(part: &TblPartRs<'a>, col: c_int) -> &'a SiftColDef {
    &part.schema.cols()[col as usize]
}
#[allow(clippy::too_many_arguments)]
fn rdr_wide_read_rs(
    t: &mut Reader<'_>,
    leaf: usize,
    p: Option<&TblPartRs<'_>>,
    v: Option<&SiftColVecC>,
    n: usize,
    dflt: u64,
    dnull: bool,
    vec: &mut SiftSrcVecC,
) -> Result<(), SiftError> {
    // SAFETY: `t.lay` is a live `SiftSrcLayoutC` with `nleaves > leaf`.
    let attno = unsafe { opt_slice(t.lay.leaf, t.lay.nleaves.max(0) as usize)[leaf].attno };
    let desc = crate::table::f2::leaf_fast::relation_desc(t.rel.as_ptr().cast());
    let att_info = crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc.cast())?;
    let attname: *const c_char = att_info.name.cast();
    let b_ptr = &raw mut t.buf[leaf];
    crate::dml::stor_direct::srcsel_leaf_buf(t.cxt.as_ptr(), b_ptr.cast(), n as u64)?;
    if t.wcxt[leaf].is_null() {
        t.wcxt[leaf] = mcxt_create_default(Some(t.cxt))?;
    }
    // SAFETY: `t.wcxt[leaf]` is owned by `t`.
    mcxt_reset(unsafe { t.wcxt[leaf].as_ref() })?;
    // SAFETY: C string literal.
    let wd_cap =
        unsafe { crate::c::sift_host_limit_get(c"wide_dict_bytes".as_ptr(), MAX_ALLOC_SIZE as i64).max(1) as usize };
    let mut wd = WideDict::new(wd_cap, crate::consts::SIFT_COL_UNIT_MAX_ROWS);
    // SAFETY: the name of a live attribute is a C string.
    let column = unsafe { core::ffi::CStr::from_ptr(attname) }.to_str().unwrap_or("?");
    let lbuf = t.buf[leaf];
    let b_data: *mut u32 = lbuf.data.cast();
    // SAFETY: `srcsel_leaf_buf` sized `lbuf.data` and `lbuf.isnull` for `n + SIFT_SRC_PAD` elements.
    let (b_data_sl, b_isnull_sl) = unsafe { (opt_slice_mut(b_data, n + SIFT_SRC_PAD), opt_slice_mut(lbuf.isnull, n)) };
    let mut has_null = false;
    let (nd, off, bytes) = {
        // SAFETY: `t.wcxt[leaf]` is owned by `t`.
        let _mcxt = unsafe { PgMcxtGuard::switch(t.wcxt[leaf]) };
        let v_nulls = v.map_or(ptr::null(), |vr| vr.nulls);
        let null_words = if v_nulls.is_null() {
            &[][..]
        } else {
            // SAFETY: `v_nulls` covers at least `n` rows.
            unsafe { opt_slice(v_nulls, n.div_ceil(64)) }
        };
        let def_ref = p.map(|pr| column_def(pr, pr.col[leaf]));
        for i in 0..n {
            let isnull = if v.is_some() { bit_is_set(null_words, i as u32) } else { dnull };
            b_data_sl[i] = 0;
            b_isnull_sl[i] = u8::from(isnull);
            if isnull {
                has_null = true;
                continue;
            }
            let d = if let (Some(vr), Some(def)) = (v, def_ref) {
                // SAFETY: `desc` is the live tuple descriptor of `t.rel`.
                crate::dml::datum_io::value_out_rs(unsafe { &*desc.cast() }, attno, def, vr, i as u32)?
            } else {
                dflt
            };
            let det = crate::table::f2::pg::datum_bytes(desc.cast(), d as usize, attno)?;
            // SAFETY: `datum_bytes` gave out `length` readable bytes.
            let value = unsafe { opt_slice(det.data.cast::<u8>(), det.length) };
            b_data_sl[i] = wd.intern(value, column)?;
        }
        let (nd, offsets, values) = (wd.len(), wd.offsets(), wd.bytes());
        let off = pg_alloc_in(ptr::null_mut(), size_of_val(offsets), false)?.cast::<u32>();
        let bytes = pg_alloc_in(ptr::null_mut(), values.len().max(1), false)?;
        // SAFETY: both buffers were just allocated for `offsets` and `values`.
        unsafe {
            opt_slice_mut(off, offsets.len()).copy_from_slice(offsets);
            opt_slice_mut(bytes, values.len()).copy_from_slice(values);
        }
        (nd, off, bytes)
    };
    drop(wd);
    b_data_sl[n..n + SIFT_SRC_PAD].fill(0);
    t.wseq += 1;
    t.dict[leaf] = SiftSrcDictC {
        // Identity only. The next window can reuse the same buffer addresses.
        id: ptr::without_provenance(0x7000_0000_0000_0000usize + t.wseq as usize),
        n: nd,
        off,
        bytes: bytes.cast(),
        order: None,
        octx: ptr::null(),
        get: None,
        full: None,
        gctx: ptr::null(),
    };
    *vec = SiftSrcVecC {
        data: b_data.cast(),
        n: n as i64,
        dict: &raw const t.dict[leaf],
        isnull: if has_null { lbuf.isnull.cast_const() } else { ptr::null() },
        ..Default::default()
    };
    Ok(())
}
fn prep_src_buf(cxt: &HostMemCtx, lbuf: &mut SiftSrcLeafBufC, n: u64) -> Result<SiftSrcBufC, SiftError> {
    crate::dml::stor_direct::srcsel_leaf_buf(cxt.as_ptr(), ptr::from_mut(lbuf).cast(), n)?;
    Ok(SiftSrcBufC { data: lbuf.data, isnull: lbuf.isnull, ovf: lbuf.ovf })
}
pub(crate) unsafe fn unit_part_col(unit: &SiftSrcUnitC, leaf: c_int) -> Option<(&mut TblPartRs<'_>, c_int)> {
    // SAFETY: `unit.priv_ptr` points to the live `TblPartRs` placed by `sift_rs_f1_rdr_next`.
    let p = unsafe { &mut *unit.priv_ptr.cast::<TblPartRs<'_>>() };
    let col = p.col[leaf as usize];
    (col >= 0).then_some((p, col))
}
fn srcsel_read_col(
    sel: &mut SiftSrcSelC,
    unit: &mut crate::dml::c_prims::CSiftColUnitRaw,
    col: c_int,
) -> Result<CSiftColVecRaw, SiftError> {
    let mut v = CSiftColVecRaw::default();
    crate::dml::stor_direct::srcsel_read(
        i64::from(col),
        ptr::from_mut(sel).cast(),
        ptr::from_mut(unit).cast(),
        (&raw mut v).cast(),
    )?;
    Ok(v)
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_read(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    vec: *mut sift_abi::handles::SiftSrcVec,
) {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, and writable `SiftSrcVecC`.
    unsafe {
        let t = &mut *impl_ptr.cast::<Reader<'_>>();
        let u = &*unit.cast::<SiftSrcUnitC>();
        let vec_r = &mut *vec.cast::<SiftSrcVecC>();
        let lf_i = leaf as usize;
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            let lf = &opt_slice(t.lay.leaf, t.lay.nleaves.max(0) as usize)[lf_i];
            let col = p.col[lf_i];
            if col < 0 {
                let n = u.nrow.max(0) as usize;
                let esz = sift_src_vtype_size[lf.vtype as usize];
                if !lf.path.is_null() || lf.parent >= 0 {
                    let nw = n.div_ceil(64);
                    let sb = prep_src_buf(t.cxt, &mut t.buf[lf_i], n as u64)?;
                    opt_slice_mut(sb.data, (n + SIFT_SRC_PAD) * esz).fill(0);
                    opt_slice_mut(sb.isnull, n).fill(1);
                    let ovf_sl = opt_slice_mut(sb.ovf, nw);
                    ovf_sl.fill(u64::MAX);
                    if (n & 63) != 0 && nw > 0 {
                        ovf_sl[nw - 1] = (1u64 << (n & 63)) - 1;
                    }
                    *vec_r = SiftSrcVecC {
                        data: sb.data.cast_const(),
                        isnull: sb.isnull.cast_const(),
                        ovf: sb.ovf.cast_const(),
                        n: n as i64,
                        ..Default::default()
                    };
                    if lf.vtype == SCV_CODE {
                        let ad = &mut t.adict[lf_i];
                        if ad.id.is_null() {
                            let off = pg_alloc_in(t.cxt.as_ptr(), 2 * size_of::<u32>(), true)?.cast::<u32>();
                            let bytes = pg_alloc_in(t.cxt.as_ptr(), 1, false)?;
                            ad.id = ptr::from_ref(ad).cast();
                            ad.n = 0;
                            ad.off = off;
                            ad.bytes = bytes.cast();
                        }
                        vec_r.dict = &raw const t.adict[lf_i];
                    }
                    return Ok(());
                }
                let desc = crate::table::f2::leaf_fast::relation_desc(t.rel.as_ptr().cast());
                let ma = crate::table::f2::pg::missing_attr(desc.cast(), lf.attno)?;
                let (d, isn) = (ma.datum as u64, ma.is_null);
                if lf.wide {
                    return rdr_wide_read_rs(t, lf_i, None, None, n, d, isn, vec_r);
                }
                let sb = prep_src_buf(t.cxt, &mut t.buf[lf_i], n as u64)?;
                let data_bytes = opt_slice_mut(sb.data, (n + SIFT_SRC_PAD) * esz);
                data_bytes.fill(0);
                *vec_r = SiftSrcVecC { data: sb.data.cast_const(), n: n as i64, ..Default::default() };
                if isn {
                    opt_slice_mut(sb.isnull, n).fill(1);
                    vec_r.isnull = sb.isnull.cast_const();
                } else {
                    let abs_v = t.absent[lf_i].v;
                    if lf.vtype == SCV_I32 {
                        let v_bytes = (abs_v as i32).to_ne_bytes();
                        for chunk in data_bytes[..n * 4].chunks_exact_mut(4) {
                            chunk.copy_from_slice(&v_bytes);
                        }
                    } else if lf.vtype == SCV_I64 {
                        let v_bytes = abs_v.to_ne_bytes();
                        for chunk in data_bytes[..n * 8].chunks_exact_mut(8) {
                            chunk.copy_from_slice(&v_bytes);
                        }
                    } else if lf.typid == FLOAT4OID || lf.typid == FLOAT8OID {
                        let f =
                            if lf.typid == FLOAT4OID { f64::from(f32::from_bits(d as u32)) } else { f64::from_bits(d) };
                        let v_bytes = f.to_ne_bytes();
                        for chunk in data_bytes[..n * 8].chunks_exact_mut(8) {
                            chunk.copy_from_slice(&v_bytes);
                        }
                    }
                }
                if lf.vtype == SCV_CODE {
                    let ad = &mut t.adict[lf_i];
                    if ad.id.is_null() {
                        let off = pg_alloc_in(t.cxt.as_ptr(), 2 * size_of::<u32>(), true)?.cast::<u32>();
                        let (len, src_p) = if isn {
                            (0usize, ptr::null())
                        } else {
                            let td = crate::table::f2::pg::packed_data(d as usize)?;
                            (td.length, td.data as *const u8)
                        };
                        let bytes = pg_alloc_in(t.cxt.as_ptr(), len + 1, false)?;
                        if len > 0 {
                            opt_slice_mut(off, 2)[1] = len as u32;
                            opt_slice_mut(bytes, len).copy_from_slice(opt_slice(src_p, len));
                        }
                        ad.id = ptr::from_ref(ad).cast();
                        ad.n = u32::from(!isn);
                        ad.off = off;
                        ad.bytes = bytes.cast();
                    }
                    vec_r.dict = &raw const t.adict[lf_i];
                }
                return Ok(());
            }
            if cstr_str(lf.name.as_ptr()) == "#present" {
                let v = srcsel_read_col(&mut t.sel, &mut p.unit, col)?;
                let vc = &*(&raw const v).cast::<SiftColVecC>();
                let vn = v.n as usize;
                let sb = prep_src_buf(t.cxt, &mut t.buf[lf_i], vn as u64)?;
                let b_data_p: *mut i64 = sb.data.cast();
                let b_data_sl = opt_slice_mut(b_data_p, vn + SIFT_SRC_PAD);
                let b_isn_sl = opt_slice_mut(sb.isnull, vn);
                let null_words = if vc.nulls.is_null() { &[][..] } else { opt_slice(vc.nulls, vn.div_ceil(64)) };
                for i in 0..vn {
                    let isnull = bit_is_set(null_words, i as u32);
                    b_isn_sl[i] = u8::from(isnull);
                    b_data_sl[i] = i64::from(!isnull);
                }
                b_data_sl[vn..vn + SIFT_SRC_PAD].fill(0);
                *vec_r = SiftSrcVecC {
                    data: sb.data.cast_const(),
                    isnull: if vc.nulls.is_null() { ptr::null() } else { sb.isnull.cast_const() },
                    n: vn as i64,
                    ..Default::default()
                };
                return Ok(());
            }
            if !lf.wide && !t.sel.compact {
                let lane_n = crate::dml::stor_direct::col_lane_n(i64::from(col), (&raw mut p.unit).cast())?;
                let mut sbuf = prep_src_buf(t.cxt, &mut t.buf[lf_i], lane_n)?;
                crate::dml::stor_direct::srcsel_read_lane(
                    i64::from(col),
                    (&raw mut t.sel).cast(),
                    (&raw mut p.unit).cast(),
                    ptr::from_ref(lf).cast(),
                    (&raw mut sbuf).cast(),
                    (&raw mut t.dict[lf_i]).cast(),
                    vec.cast(),
                )?;
                return Ok(());
            }
            let mut v = srcsel_read_col(&mut t.sel, &mut p.unit, col)?;
            let vc = &*(&raw const v).cast::<SiftColVecC>();
            if lf.wide && !(t.raw[lf_i] && !vc.dict.is_null()) {
                return rdr_wide_read_rs(t, lf_i, Some(p), Some(vc), v.n as usize, 0, false, vec_r);
            }
            let mut sbuf = prep_src_buf(t.cxt, &mut t.buf[lf_i], u64::from(v.n))?;
            crate::dml::stor_direct::srcsel_fill(
                (&raw mut t.sel).cast(),
                ptr::from_ref(lf).cast(),
                (&raw mut v).cast(),
                (&raw mut sbuf).cast(),
                (&raw mut t.dict[lf_i]).cast(),
                vec.cast(),
            )?;
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_filter_types(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, bitmap, and output bool.
    unsafe {
        let t = &mut *impl_ptr.cast::<Reader<'_>>();
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            let col = p.col[leaf as usize];
            if col < 0 {
                *known = false;
            } else {
                let lf = &opt_slice(t.lay.leaf, t.lay.nleaves.max(0) as usize)[leaf as usize];
                *known = crate::dml::stor_direct::srcsel_filter_types(
                    i64::from(col),
                    (&raw mut t.sel).cast(),
                    p.src,
                    (&raw mut p.unit).cast(),
                    bits.cast(),
                    u64::from(lf.typid),
                    u64::from(lf.astext),
                    u64::from(types),
                )? != 0;
            }
            Ok(sift_srcsel_rows_left(bits, u.nrow as u32))
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_rows(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
) -> c_int {
    // SAFETY: caller passes live `SiftF1TblRs` and `SiftSrcUnitC`.
    unsafe {
        let t = &*impl_ptr.cast::<Reader<'_>>();
        if t.sel.compact {
            return -1;
        }
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            Ok(crate::dml::stor_direct::f1_unit_rows((&raw mut p.unit).cast())? as c_int)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_head(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    desc: bool,
    want: u32,
    out: *mut SiftCHeadEnt,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, and output `SiftCHeadEnt`.
    unsafe {
        let t = &*impl_ptr.cast::<Reader<'_>>();
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            let col = p.col[leaf as usize];
            if t.sel.compact || col < 0 {
                return Ok(false);
            }
            Ok(crate::dml::stor_direct::f1_unit_head(
                i64::from(col),
                (&raw mut p.unit).cast(),
                out.cast(),
                u64::from(desc),
                u64::from(want),
            )? != 0)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_agg(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    agg: *mut SiftSrcUnitAgg,
) -> bool {
    // SAFETY: caller passes live `SiftSrcUnitC` and writable `SiftSrcUnitAgg`.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(&*unit.cast::<SiftSrcUnitC>(), leaf) else {
                return Ok(false);
            };
            crate::reader::unit::f1_unit_agg_impl((&raw const p.unit).cast(), col, column_def(p, col), &mut *agg.cast())
        })
    }
}
fn ensure_hcx(t: &mut Reader<'_>) -> Result<*mut HostMemCtx, SiftError> {
    if t.hcx.is_null() {
        t.hcx = crate::table::f2::pg::window_context(t.cxt.as_ptr().cast())?.cast();
    }
    // SAFETY: `t.hcx` is owned by `t`.
    mcxt_reset(unsafe { t.hcx.as_ref() })?;
    Ok(t.hcx)
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_hist(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    dim: c_int,
    need: *const SiftSrcRollupNeed,
    h: *mut SiftSrcHist,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, `need`, and `h`.
    unsafe {
        let t = &mut *impl_ptr.cast::<Reader<'_>>();
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let lf = dim % SIFT_SRC_CAL;
            let Some((p, col)) = unit_part_col(u, lf) else {
                return Ok(false);
            };
            crate::dml::stor_direct::unit_hist(
                p,
                dim - lf + col,
                ptr::from_ref(column_def(p, col)).cast(),
                hcx,
                need.cast(),
                (&raw mut t.hdict).cast(),
                h.cast(),
            )
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_rollup(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    list: c_int,
    need: *const SiftSrcRollupNeed,
    r: *mut SiftSrcRollup,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, `need`, and `r`.
    unsafe {
        let t = &mut *impl_ptr.cast::<Reader<'_>>();
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            let col = if list < 0 { -1 } else { p.col[list as usize] };
            if list >= 0 && col < 0 {
                return Ok(false);
            }
            crate::dml::stor_direct::unit_rollup(p, col, hcx, need.cast(), t.rdict.as_mut_ptr().cast(), r.cast())
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_presence(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    pr: *mut SiftSrcPresence,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, and `pr`.
    unsafe {
        let t = &mut *impl_ptr.cast::<Reader<'_>>();
        let u = &*unit.cast::<SiftSrcUnitC>();
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let Some((p, col)) = unit_part_col(u, leaf) else {
                return Ok(false);
            };
            crate::reader::unit::f1_unit_presence_impl((&raw const p.unit).cast(), col, hcx, pr.cast())
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_seg(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
) -> *const SiftColSegmentC {
    // SAFETY: caller passes a live `SiftSrcUnitC`.
    unsafe {
        let u = &*unit.cast::<SiftSrcUnitC>();
        let p = &*u.priv_ptr.cast::<TblPartRs<'_>>();
        let (mut seg, mut idx) = (ptr::null_mut(), 0u32);
        if sift_col_unit_stored((&raw const p.unit).cast(), &mut seg, &mut idx) { seg } else { ptr::null() }
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_seg_hist(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    dim: c_int,
    h: *mut SiftSrcHist,
) -> bool {
    // SAFETY: caller passes a live `SiftSrcUnitC` and `h`.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(&*unit.cast::<SiftSrcUnitC>(), dim) else {
                return Ok(false);
            };
            crate::reader::unit::f1_seg_hist_impl(
                (&raw const p.unit).cast(),
                col,
                p.leaf_of_col.as_ptr(),
                &mut *h.cast(),
            )
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_f1_tbl_preagg(rel: *mut HostRel, pa: *mut SiftSrcPreagg) {
    // SAFETY: caller passes an open relation and writable `SiftSrcPreagg`.
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel(&*rel)?;
            let l = layout_of_rs(&*rel, st)?;
            let schema = (*l).schema;
            let mut sp = SiftCPaggSpecC::new_zeroed();
            pagg_spec(&*rel, &*schema.cast(), &mut sp)?;
            sift_ktab_spec(schema.cast(), (&raw mut sp).cast());
            sift_src_preagg_spec((&raw const sp).cast(), pa.cast());
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_stats(rel: *mut HostRel, out_st: *mut SiftSrcStats) {
    // SAFETY: caller passes an open relation and writable `SiftSrcStatsC`.
    unsafe {
        tbl_pg_void(rel, || {
            let host = &*rel;
            let tr = tbl_rel(host)?;
            refresh(host, tr)?;
            let l = layout_of_rs(host, tr)?;
            let cur = &*(*l).schema.cast::<SiftColSchema>();
            let nunits = (tr.dir_next_vb() / u64::from(SIFT_SB_PAGES) + 1) as f64;
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0);
            let tab = crate::table::f2::pg::tuple_stats(rel, relid as u32)?;
            let dead = f64::from_bits(tab.dead.to_bits());
            let nrows = f64::from_bits(tab.tuples.to_bits()).max(0.0);
            let stats = &mut *out_st.cast::<SiftSrcStatsC>();
            *stats = SiftSrcStatsC::new_zeroed();
            stats.nrows = nrows;
            stats.nunits = nunits;
            stats.allvisible_frac = 1.0;
            let wbufs_copy = tr.wbufs_copy();
            let exact_frac = exact_share(wbufs_copy.iter().map(|s| s.vcap), dead, nunits, u64::from(SIFT_SB_PAGES));
            refresh(host, tr)?;
            let pages_io = f1_pages(rel);
            let mut pages = 0.0f64;
            for seg in tr.wbufs_mut() {
                load_wbuf_rs(&pages_io, seg)?;
                pages += f64::from(seg.npages);
            }
            let nblks = (crate::table::f2::pg::blocks(rel)? as u64).max(1) as f64;
            stats.exact_frac = exact_frac;
            stats.row_frac = (pages / nblks).min(1.0);
            let mut ls_buf = vec![0u8; SIFT_COL_MAX_COLS * col_off::LEAF_STATS_SIZE];
            let mut wovf = [false; SIFT_COL_MAX_COLS];
            let mut wjnull = [false; SIFT_COL_MAX_COLS];
            path_stats_rs(host, tr, &mut ls_buf, &mut wovf, &mut wjnull)?;
            let nleaves = (cur.ncols_raw() - 1).max(0) as usize;
            crate::dml::stor_direct::leaf_stats(
                nleaves as i64,
                cur.cols().as_ptr().cast(),
                ls_buf.as_mut_ptr().cast(),
                wovf.as_mut_ptr().cast(),
                wjnull.as_mut_ptr().cast(),
                out_st.cast(),
            )?;
            let sv = F1SchemaView::from_ref(cur);
            for (slot, def) in stats.ndistinct.iter_mut().take(nleaves).zip(sv.cols()) {
                if def.attno > 0 && !def.path.is_null() && *def.path != 0 {
                    continue;
                }
                let st_a = crate::table::f2::pg::distinct_stats(relid as u32, def.attno)?;
                if st_a.ok {
                    let mut nd = f64::from_bits(st_a.distinct.to_bits());
                    if nd < 0.0 {
                        nd *= -nrows;
                    }
                    *slot = nd;
                }
            }
            Ok(())
        });
    }
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct SiftF1TblReaderOps {
    layout: unsafe extern "C" fn(*mut HostRel) -> *mut SiftSrcLayout,
    stats: unsafe extern "C" fn(*mut HostRel, *mut SiftSrcStats),
    preagg: unsafe extern "C" fn(*mut HostRel, *mut SiftSrcPreagg),
    key_leaf: Option<unsafe extern "C" fn(*mut HostRel) -> c_int>,
    open: unsafe extern "C" fn(
        *mut HostRel,
        *mut HostRel,
        *mut sift_abi::HostSnap,
        *mut HostMemCtx,
        *const super::reader_exec::TblViewHdr,
    ) -> *mut SiftF1TblRs,
    view_size: unsafe extern "C" fn(*mut SiftF1TblRs) -> usize,
    view_export: unsafe extern "C" fn(*mut SiftF1TblRs, *mut u8),
    close: unsafe extern "C" fn(*mut SiftF1TblRs),
    pruned: unsafe extern "C" fn(*mut SiftF1TblRs, *mut SiftAggGranCounts),
    source_layout: unsafe extern "C" fn(*const SiftF1TblRs) -> *const SiftSrcLayout,
    nsb: unsafe extern "C" fn(*mut SiftF1TblRs) -> u32,
    select: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftFilter),
    begin: unsafe extern "C" fn(*mut SiftF1TblRs, u32, u32, *const SiftSrcPrune, c_int),
    elems: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const sift_abi::handles::SiftColPrune)>,
    next: unsafe extern "C" fn(*mut SiftF1TblRs, *mut SiftSrcUnit) -> bool,
    zone:
        Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut sift_abi::handles::SiftSrcZone)>,
    live: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, *mut u64),
    vet_needed: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit) -> bool,
    vet: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, *mut u64),
    filter_types: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, u32, *mut u64, *mut bool) -> bool,
    read: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut sift_abi::handles::SiftSrcVec),
    dict_match:
        unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, c_int, *const SiftColValue, *mut u64) -> bool,
    filter_text: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        c_int,
        *const SiftColValue,
        bool,
        *mut u64,
        *mut bool,
    ) -> bool,
    tids: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        *const u32,
        c_int,
        *mut sift_abi::ffi::CItemPointerData,
    ),
    unit_head: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, bool, u32, *mut SiftCHeadEnt) -> bool,
    unit_rows: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit) -> c_int,
    unit_agg: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut SiftSrcUnitAgg) -> bool,
    unit_hist: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        *const SiftSrcRollupNeed,
        *mut SiftSrcHist,
    ) -> bool,
    unit_rollup: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        *const SiftSrcRollupNeed,
        *mut SiftSrcRollup,
    ) -> bool,
    unit_presence: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut SiftSrcPresence) -> bool,
    unit_seg: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit) -> *const SiftColSegmentC,
    super_fn: Option<unsafe extern "C" fn(*mut SiftF1TblRs, bool)>,
    split: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit)>,
    unit_except: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int) -> bool>,
    unit_keeps_except: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int) -> bool>,
    unit_hll: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut *const u8) -> bool>,
    unit_bridge: Option<
        unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, *const sift_abi::handles::SiftTidBridge) -> bool,
    >,
    seg_count: Option<
        unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, c_int, *const SiftColValue, *mut u64) -> bool,
    >,
    seg_elem_count: Option<
        unsafe extern "C" fn(
            *mut SiftF1TblRs,
            *const SiftSrcUnit,
            *const sift_abi::handles::SiftColPred,
            *mut u64,
        ) -> bool,
    >,
    seg_range_count: Option<
        unsafe extern "C" fn(
            *mut SiftF1TblRs,
            *const SiftSrcUnit,
            c_int,
            *const crate::scan::SiftColRangeC,
            *mut HostMemCtx,
            *mut u64,
            *mut *mut sift_abi::PgBitmapset,
        ) -> bool,
    >,
    seg_hist: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut SiftSrcHist) -> bool,
}
const _: () = assert!(size_of::<SiftF1TblReaderOps>() == size_of::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>());
#[unsafe(no_mangle)]
pub(crate) static sift_f1_tbl_reader: SiftF1TblReaderOps = SiftF1TblReaderOps {
    layout: super::reader_exec::sift_f1_tbl_layout,
    stats: sift_f1_tbl_stats,
    preagg: sift_f1_tbl_preagg,
    key_leaf: None,
    open: super::reader_exec::sift_rs_f1_rdr_open,
    view_size: super::reader_exec::sift_rs_f1_rdr_view_size,
    view_export: super::reader_exec::sift_rs_f1_rdr_view_export,
    close: super::reader_exec::sift_rs_f1_rdr_close,
    pruned: super::reader_exec::sift_rs_f1_rdr_pruned,
    source_layout: super::reader_exec::sift_rs_f1_rdr_source_layout,
    nsb: super::reader_exec::sift_rs_f1_rdr_nsb,
    select: super::reader_exec::sift_rs_f1_rdr_select,
    begin: super::reader_exec::sift_rs_f1_rdr_begin,
    elems: None,
    next: super::reader_exec::sift_rs_f1_rdr_next,
    zone: None,
    live: super::reader_exec::sift_rs_f1_rdr_live,
    vet_needed: super::reader_exec::sift_rs_f1_rdr_vet_needed,
    vet: super::reader_exec::sift_rs_f1_rdr_vet,
    filter_types: sift_rs_f1_rdr_filter_types,
    read: sift_f1_tbl_read,
    dict_match: super::reader_exec::sift_f1_tbl_dict_match,
    filter_text: super::reader_exec::sift_f1_tbl_filter_text,
    tids: super::reader_exec::sift_rs_f1_rdr_tids,
    unit_head: sift_rs_f1_rdr_unit_head,
    unit_rows: sift_rs_f1_rdr_unit_rows,
    unit_agg: sift_rs_f1_rdr_unit_agg,
    unit_hist: sift_rs_f1_rdr_unit_hist,
    unit_rollup: sift_rs_f1_rdr_unit_rollup,
    unit_presence: sift_rs_f1_rdr_unit_presence,
    unit_seg: sift_rs_f1_rdr_unit_seg,
    super_fn: None,
    split: None,
    unit_except: None,
    unit_keeps_except: None,
    unit_hll: None,
    unit_bridge: None,
    seg_count: None,
    seg_elem_count: None,
    seg_range_count: None,
    seg_hist: sift_rs_f1_rdr_seg_hist,
};
