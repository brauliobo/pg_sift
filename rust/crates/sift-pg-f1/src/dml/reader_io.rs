use crate::abi::consts::{MAX_ALLOC_SIZE, SCV_CODE, SCV_I32, SCV_I64, SIFT_PAGEMASK_WORDS};
use crate::abi::ws::{SiftSrcBufC, SiftSrcDictC, SiftSrcSelC, SiftSrcUnitC, SiftSrcVecC};
use crate::core::store_card::SiftSrcStatsC;
use crate::dml::aux_bulk::path_stats_rs;
use crate::dml::c_prims::{ChildCtx, child_ctx};
use crate::dml::core::{load_wbuf_rs, refresh};
use crate::dml::core_orch::tbl_rel;
use crate::dml::gscan_exec::sb_is_plain;
use crate::dml::leaf::{SIFT_COL_MAX_COLS, SIFT_SB_PAGES, SIFT_SRC_CAL, SIFT_SRC_PAD};
use crate::dml::open_table::F1Table;
use crate::dml::reader_exec::{Reader, SiftF1TblRs, TblPartRs, row_bits};
use crate::dml::scan::exec::filter_page_vers_rs;
use crate::dml::seg_layout::{layout_of_rs, pagg_spec};
use crate::dml::versions::SegmentVersions;
use crate::pagg::reader_preagg::sift_src_preagg_spec;
use crate::pagg::types::SiftCPaggSpecC;
use crate::scan::unit::seg::sift_col_unit_stored;
use crate::store::pages::f1_pages;
use crate::store_run::sel::{sift_src_vtype_size, sift_srcsel_rows_left};
use crate::table::col::api::SiftColDef;
use crate::table::col::ktab::sift_ktab_spec;
use crate::table::common::{cstr_str, pg_alloc_in, tbl_pg_val, tbl_pg_void};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::HostRel;
use sift_abi::bits::mask_words;
use sift_abi::handles::{SiftColValue, SiftFilter, SiftSrcLayout, SiftSrcPrune, SiftSrcUnit};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_f1_store::ws_abi_types::SiftAggGranCountsC;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgSlice};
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
    v: Option<&super::datum_io::Decoded<'_>>,
    n: usize,
    dflt: u64,
    dnull: bool,
    vec: &mut SiftSrcVecC,
) -> Result<(), SiftError> {
    let attno = t.leaves[leaf].attno;
    let desc = super::seal::descriptor(t.rel);
    let attr = super::datum_io::attribute(desc, attno as usize)?;

    let lbuf = prep_src_buf(t.cxt, &mut t.buf[leaf], n as u64)?;
    let cx = scratch_context(t.cxt, &mut t.wcxt[leaf], false)?;
    let wd_cap = sift_pg_base::c::limit_of(c"wide_dict_bytes", MAX_ALLOC_SIZE as i64).max(1) as usize;
    let mut wd = WideDict::new(wd_cap, crate::consts::SIFT_COL_UNIT_MAX_ROWS);
    let column = attr.name.to_str().unwrap_or("?");
    let b_data: *mut u32 = lbuf.data.as_mut_ptr().cast();
    // SAFETY: the leaf buffer has one eight-byte lane and one null byte per padded row.
    let b_data_sl = unsafe { opt_slice_mut(b_data, n + SIFT_SRC_PAD) };
    let b_isnull_sl = &mut lbuf.nulls[..n];
    let mut has_null = false;
    let (nd, off, bytes) = {
        // SAFETY: `t.wcxt[leaf]` is owned by `t`.
        let _mcxt = unsafe { PgMcxtGuard::switch(cx.as_ptr()) };
        let def_ref = p.map(|pr| column_def(pr, pr.col[leaf]));
        for i in 0..n {
            let isnull = if let Some(col) = v { col.flags(i as u32)?.0 } else { dnull };
            b_data_sl[i] = 0;
            b_isnull_sl[i] = u8::from(isnull);
            if isnull {
                has_null = true;
                continue;
            }
            let d = if let (Some(vr), Some(def)) = (v, def_ref) { vr.datum(&attr, def, i)? } else { dflt };
            let det = crate::table::f2::pg::datum_bytes(ptr::from_ref(desc).cast_mut().cast(), d as usize, attno)?;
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
        isnull: if has_null { lbuf.nulls.as_ptr() } else { ptr::null() },
        ..Default::default()
    };
    Ok(())
}
pub(super) struct LeafBuffer<'a> {
    data: PgSlice<'a, u64>,
    nulls: PgSlice<'a, u8>,
    overflow: PgSlice<'a, u64>,
}
impl LeafBuffer<'_> {
    fn as_c(&mut self) -> SiftSrcBufC {
        SiftSrcBufC {
            data: self.data.as_mut_ptr().cast(),
            isnull: self.nulls.as_mut_ptr(),
            ovf: self.overflow.as_mut_ptr(),
        }
    }
}
fn prep_src_buf<'a, 'b>(
    cxt: &'a HostMemCtx,
    buf: &'b mut Option<LeafBuffer<'a>>,
    n: u64,
) -> Result<&'b mut LeafBuffer<'a>, SiftError> {
    let need = n as usize + SIFT_SRC_PAD;
    if buf.as_ref().is_none_or(|current| current.data.len() < need) {
        *buf = None;
        let cap = need.max(4096);
        // SAFETY: the reader and its leaf buffers belong to this context.
        let cx = unsafe { McxtRef::from_raw(cxt.as_ptr()) };
        *buf = Some(LeafBuffer {
            data: cx.zeroed_slice(cap)?,
            nulls: cx.zeroed_slice(cap)?,
            overflow: cx.zeroed_slice(mask_words(cap))?,
        });
    }
    buf.as_mut().ok_or_else(|| SiftError::invariant("missing reader buffer"))
}
pub(crate) unsafe fn unit_part_col(unit: &SiftSrcUnitC, leaf: c_int) -> Option<(&mut TblPartRs<'_>, c_int)> {
    // SAFETY: `unit.priv_ptr` points to the live `TblPartRs` placed by `sift_rs_f1_rdr_next`.
    let p = unsafe { &mut *unit.priv_ptr.cast::<TblPartRs<'_>>() };
    let col = p.col[leaf as usize];
    (col >= 0).then_some((p, col))
}
fn srcsel_read_col(
    sel: &mut SiftSrcSelC,
    unit: &mut crate::abi::ws::SiftColUnitC,
    col: c_int,
) -> Result<SiftColVecC, SiftError> {
    let mut v = SiftColVecC::default();
    crate::dml::stor_direct::srcsel_read(i64::from(col), sel, unit, &mut v)?;
    Ok(v)
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_read(
    t: &mut Reader<'_>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    vec_r: &mut SiftSrcVecC,
) {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, and writable `SiftSrcVecC`.
    unsafe {
        let u = unit;

        let lf_i = leaf as usize;
        tbl_pg_void(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            let lf = &t.leaves[lf_i];
            let col = p.col[lf_i];
            if col < 0 {
                let n = u.nrow.max(0) as usize;
                let esz = sift_src_vtype_size[lf.vtype as usize];
                if !lf.path.is_null() || lf.parent >= 0 {
                    let nw = n.div_ceil(64);
                    let sb = prep_src_buf(t.cxt, &mut t.buf[lf_i], n as u64)?.as_c();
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
                let desc = crate::table::f2::leaf_fast::relation_desc(t.rel);
                let ma = crate::table::f2::pg::missing_attr(ptr::from_ref(desc).cast_mut(), lf.attno)?;
                let (d, isn) = (ma.datum as u64, ma.is_null);
                if lf.wide {
                    return rdr_wide_read_rs(t, lf_i, None, None, n, d, isn, vec_r);
                }
                let sb = prep_src_buf(t.cxt, &mut t.buf[lf_i], n as u64)?.as_c();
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
                let vc = &v;
                let vn = v.n as usize;
                let sb = prep_src_buf(t.cxt, &mut t.buf[lf_i], vn as u64)?.as_c();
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
                let lane_n = crate::dml::stor_direct::col_lane_n(i64::from(col), &mut p.unit)?;
                let sbuf = prep_src_buf(t.cxt, &mut t.buf[lf_i], lane_n)?.as_c();
                crate::dml::stor_direct::srcsel_read_lane(
                    i64::from(col),
                    &mut t.sel,
                    &mut p.unit,
                    lf,
                    &sbuf,
                    &mut t.dict[lf_i],
                    vec_r,
                )?;
                return Ok(());
            }
            let v = srcsel_read_col(&mut t.sel, &mut p.unit, col)?;
            let vc = &v;
            if lf.wide && !(t.raw[lf_i] && !vc.dict.is_null()) {
                return rdr_wide_read_rs(
                    t,
                    lf_i,
                    Some(p),
                    Some(&super::datum_io::Decoded::borrow(vc)),
                    v.n as usize,
                    0,
                    false,
                    vec_r,
                );
            }
            let sbuf = prep_src_buf(t.cxt, &mut t.buf[lf_i], u64::from(v.n))?.as_c();
            crate::dml::stor_direct::srcsel_fill(&mut t.sel, lf, &v, &sbuf, &mut t.dict[lf_i], vec_r)?;
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_filter_types(
    t: &mut Reader<'_>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: Option<core::ptr::NonNull<u64>>,
    known: &mut core::mem::MaybeUninit<bool>,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, bitmap, and output bool.
    unsafe {
        let bits = row_bits(unit, bits);
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *unit.priv_ptr.cast::<TblPartRs<'_>>();
            let col = p.col[leaf as usize];
            if col < 0 {
                known.write(false);
            } else {
                let lf = &t.leaves[leaf as usize];
                known.write(crate::dml::stor_direct::srcsel_filter_types(
                    i64::from(col),
                    &mut t.sel,
                    &mut p.unit,
                    bits,
                    u64::from(lf.typid),
                    u64::from(lf.astext),
                    u64::from(types),
                )?);
            }
            Ok(sift_srcsel_rows_left(bits))
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_rows(t: &Reader<'_>, unit: &SiftSrcUnitC) -> c_int {
    // SAFETY: caller passes live `SiftF1TblRs` and `SiftSrcUnitC`.
    unsafe {
        if t.sel.compact {
            return -1;
        }
        let u = unit;
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            Ok(crate::dml::stor_direct::f1_unit_rows(&mut p.unit)? as c_int)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_head(
    t: &Reader<'_>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    desc: bool,
    want: u32,
    out: Option<core::ptr::NonNull<crate::abi::ws::SiftCHeadEntC>>,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, and output `SiftCHeadEnt`.
    unsafe {
        let u = unit;
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            let col = p.col[leaf as usize];
            if t.sel.compact || col < 0 {
                return Ok(false);
            }
            Ok(crate::dml::stor_direct::f1_unit_head(
                i64::from(col),
                &p.unit,
                opt_slice_mut(out.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr), want as usize),
                desc,
            )?)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_agg(
    _impl_ptr: Option<&Reader<'_>>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    agg: &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcUnitAggC>,
) -> bool {
    // SAFETY: caller passes live `SiftSrcUnitC` and writable `SiftSrcUnitAgg`.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(unit, leaf) else {
                return Ok(false);
            };
            crate::reader::unit::f1_unit_agg_impl(&p.unit, col, column_def(p, col), agg)
        })
    }
}
fn scratch_context<'s, 'a>(
    parent: &'a HostMemCtx,
    slot: &'s mut Option<ChildCtx<'a>>,
    window: bool,
) -> Result<McxtRef<'s>, SiftError> {
    let cx = match slot {
        Some(cx) => {
            cx.reset()?;
            cx
        }
        None => {
            let new = super::reader_exec::reader_context(parent, window)?.as_ptr();
            // SAFETY: a new child of the context of the reader, which holds the slot.
            slot.insert(unsafe { child_ctx(new) }?)
        }
    };
    Ok(cx.mcxt())
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_hist(
    t: &mut Reader<'_>,
    unit: &SiftSrcUnitC,
    dim: c_int,
    need: &crate::abi::ws::SiftSrcRollupNeedC,
    h: &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcHistC>,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, `need`, and `h`.
    unsafe {
        let u = unit;
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = scratch_context(t.cxt, &mut t.hcx, true)?;
            let lf = dim % SIFT_SRC_CAL;
            let Some((p, col)) = unit_part_col(u, lf) else {
                return Ok(false);
            };
            crate::dml::stor_direct::unit_hist(p, dim - lf + col, column_def(p, col), hcx, need, &mut t.hdict, h)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_rollup(
    t: &mut Reader<'_>,
    unit: &SiftSrcUnitC,
    list: c_int,
    need: &crate::abi::ws::SiftSrcRollupNeedC,
    r: &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcRollupC>,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, `need`, and `r`.
    unsafe {
        let u = unit;
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = scratch_context(t.cxt, &mut t.hcx, true)?;
            let p = &mut *u.priv_ptr.cast::<TblPartRs<'_>>();
            let col = if list < 0 { -1 } else { p.col[list as usize] };
            if list >= 0 && col < 0 {
                return Ok(false);
            }
            crate::dml::stor_direct::unit_rollup(p, col, hcx, need, &mut t.rdict, r)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_presence(
    t: &mut Reader<'_>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    pr: &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcPresenceC>,
) -> bool {
    // SAFETY: caller passes live `SiftF1TblRs`, `SiftSrcUnitC`, and `pr`.
    unsafe {
        let u = unit;
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = scratch_context(t.cxt, &mut t.hcx, true)?;
            let Some((p, col)) = unit_part_col(u, leaf) else {
                return Ok(false);
            };
            crate::reader::unit::f1_unit_presence_impl(&p.unit, col, hcx, pr)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_seg(
    _impl_ptr: Option<&Reader<'_>>,
    unit: &SiftSrcUnitC,
) -> *const SiftColSegmentC {
    // SAFETY: caller passes a live `SiftSrcUnitC`.
    unsafe {
        let u = unit;
        let p = &*u.priv_ptr.cast::<TblPartRs<'_>>();

        sift_col_unit_stored(&p.unit).map_or(ptr::null(), |(s, _)| s)
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_seg_hist(
    _impl_ptr: Option<&Reader<'_>>,
    unit: &SiftSrcUnitC,
    dim: c_int,
    h: &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcHistC>,
) -> bool {
    // SAFETY: caller passes a live `SiftSrcUnitC` and `h`.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(unit, dim) else {
                return Ok(false);
            };
            crate::reader::unit::f1_seg_hist_impl(&p.unit, col, Some(&p.leaf_of_col), h)
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_f1_tbl_preagg(rel: &HostRel, pa: &mut crate::pagg::reader_preagg::SiftSrcPreaggC) {
    // SAFETY: caller passes an open relation and writable `SiftSrcPreagg`.
    unsafe {
        tbl_pg_void(rel.as_ptr(), || {
            let st = tbl_rel(rel)?;
            let l = layout_of_rs(rel, st)?;
            let schema = l.view().schema.raw();
            let mut sp = SiftCPaggSpecC::new_zeroed();
            pagg_spec(rel, l.view().schema, &mut sp)?;
            sift_ktab_spec(schema, &mut *(&raw mut sp).cast());
            sift_src_preagg_spec(&*(&raw const sp).cast(), pa);
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_stats(rel: &HostRel, out_st: &mut core::mem::MaybeUninit<SiftSrcStatsC>) {
    // SAFETY: caller passes an open relation and writable `SiftSrcStatsC`.
    unsafe {
        tbl_pg_void(rel.as_ptr(), || {
            let host = rel;
            let tr = tbl_rel(host)?;
            refresh(host, tr)?;
            let l = layout_of_rs(host, tr)?;
            let sv = l.view().schema;
            let nunits = (tr.dir_next_vb() / u64::from(SIFT_SB_PAGES) + 1) as f64;
            let relid = u64::from(crate::table::leaf::rel_id(&rel));
            let tab = crate::table::f2::pg::tuple_stats(rel.as_ptr(), relid as u32)?;
            let dead = f64::from_bits(tab.dead.to_bits());
            let nrows = f64::from_bits(tab.tuples.to_bits()).max(0.0);
            let stats = out_st.write(SiftSrcStatsC::new_zeroed());
            stats.nrows = nrows;
            stats.nunits = nunits;
            stats.allvisible_frac = 1.0;
            let wbufs_copy = tr.wbufs_copy();
            let exact_frac = exact_share(wbufs_copy.iter().map(|s| s.vcap), dead, nunits, u64::from(SIFT_SB_PAGES));
            refresh(host, tr)?;
            let pages_io = f1_pages(host);
            let mut pages = 0.0f64;
            for seg in tr.wbufs_mut() {
                load_wbuf_rs(&pages_io, seg)?;
                pages += f64::from(seg.npages);
            }
            let nblks = (crate::table::f2::pg::blocks(rel.as_ptr())? as u64).max(1) as f64;
            stats.exact_frac = exact_frac;
            stats.row_frac = (pages / nblks).min(1.0);
            let mut ls_buf = vec![crate::seg::SiftColLeafStatsC::default(); SIFT_COL_MAX_COLS];
            let mut wovf = [false; SIFT_COL_MAX_COLS];
            let mut wjnull = [false; SIFT_COL_MAX_COLS];
            path_stats_rs(host, tr, &mut ls_buf, &mut wovf, &mut wjnull)?;
            let nleaves = sv.ncols().saturating_sub(1);

            crate::dml::stor_direct::leaf_stats(&sv.cols()[..nleaves], &ls_buf, &wovf, &wjnull, stats)?;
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
    layout: unsafe extern "C" fn(&HostRel) -> *mut SiftSrcLayout,
    stats: unsafe extern "C" fn(&HostRel, &mut core::mem::MaybeUninit<SiftSrcStatsC>),
    preagg: unsafe extern "C" fn(&HostRel, &mut crate::pagg::reader_preagg::SiftSrcPreaggC),
    key_leaf: Option<unsafe extern "C" fn(*mut HostRel) -> c_int>,
    open: unsafe extern "C" fn(
        &HostRel,
        Option<&HostRel>,
        &sift_abi::HostSnap,
        &HostMemCtx,
        Option<core::ptr::NonNull<super::reader_exec::TblViewHdr>>,
    ) -> *mut SiftF1TblRs,
    view_size: unsafe extern "C" fn(&Reader<'_>) -> usize,
    view_export: unsafe extern "C" fn(&Reader<'_>, core::ptr::NonNull<super::reader_exec::TblViewHdr>),
    close: unsafe extern "C" fn(&mut Reader<'_>),
    pruned: unsafe extern "C" fn(&Reader<'_>, &mut SiftAggGranCountsC),
    source_layout: unsafe extern "C" fn(&Reader<'_>) -> *const SiftSrcLayout,
    nsb: unsafe extern "C" fn(&Reader<'_>) -> u32,
    select: unsafe extern "C" fn(&mut Reader<'_>, Option<&SiftFilter>),
    begin: unsafe extern "C" fn(&mut Reader<'_>, u32, u32, Option<&SiftSrcPrune>, c_int),
    elems: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const sift_abi::handles::SiftColPrune)>,
    next: unsafe extern "C" fn(&mut Reader<'_>, &mut SiftSrcUnitC) -> bool,
    zone:
        Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut sift_abi::handles::SiftSrcZone)>,
    live: unsafe extern "C" fn(&mut Reader<'_>, &SiftSrcUnitC, Option<core::ptr::NonNull<core::mem::MaybeUninit<u64>>>),
    vet_needed: unsafe extern "C" fn(Option<&Reader<'_>>, &SiftSrcUnitC) -> bool,
    vet: unsafe extern "C" fn(&mut Reader<'_>, &SiftSrcUnitC, Option<core::ptr::NonNull<u64>>),
    filter_types: unsafe extern "C" fn(
        &mut Reader<'_>,
        &SiftSrcUnitC,
        c_int,
        u32,
        Option<core::ptr::NonNull<u64>>,
        &mut core::mem::MaybeUninit<bool>,
    ) -> bool,
    read: unsafe extern "C" fn(&mut Reader<'_>, &SiftSrcUnitC, c_int, &mut SiftSrcVecC),
    dict_match: unsafe extern "C" fn(
        Option<&Reader<'_>>,
        &SiftSrcUnitC,
        c_int,
        c_int,
        &crate::table::col::dict::SiftColValueC,
        Option<core::ptr::NonNull<u64>>,
    ) -> bool,
    filter_text: unsafe extern "C" fn(
        &Reader<'_>,
        &SiftSrcUnitC,
        c_int,
        c_int,
        &crate::table::col::dict::SiftColValueC,
        bool,
        Option<core::ptr::NonNull<u64>>,
        &mut core::mem::MaybeUninit<bool>,
    ) -> bool,
    tids: unsafe extern "C" fn(
        &mut Reader<'_>,
        &SiftSrcUnitC,
        Option<core::ptr::NonNull<u32>>,
        c_int,
        Option<core::ptr::NonNull<sift_abi::ffi::CItemPointerData>>,
    ),
    unit_head: unsafe extern "C" fn(
        &Reader<'_>,
        &SiftSrcUnitC,
        c_int,
        bool,
        u32,
        Option<core::ptr::NonNull<crate::abi::ws::SiftCHeadEntC>>,
    ) -> bool,
    unit_rows: unsafe extern "C" fn(&Reader<'_>, &SiftSrcUnitC) -> c_int,
    unit_agg: unsafe extern "C" fn(
        Option<&Reader<'_>>,
        &SiftSrcUnitC,
        c_int,
        &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcUnitAggC>,
    ) -> bool,
    unit_hist: unsafe extern "C" fn(
        &mut Reader<'_>,
        &SiftSrcUnitC,
        c_int,
        &crate::abi::ws::SiftSrcRollupNeedC,
        &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcHistC>,
    ) -> bool,
    unit_rollup: unsafe extern "C" fn(
        &mut Reader<'_>,
        &SiftSrcUnitC,
        c_int,
        &crate::abi::ws::SiftSrcRollupNeedC,
        &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcRollupC>,
    ) -> bool,
    unit_presence: unsafe extern "C" fn(
        &mut Reader<'_>,
        &SiftSrcUnitC,
        c_int,
        &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcPresenceC>,
    ) -> bool,
    unit_seg: unsafe extern "C" fn(Option<&Reader<'_>>, &SiftSrcUnitC) -> *const SiftColSegmentC,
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
    seg_hist: unsafe extern "C" fn(
        Option<&Reader<'_>>,
        &SiftSrcUnitC,
        c_int,
        &mut core::mem::MaybeUninit<crate::abi::ws::SiftSrcHistC>,
    ) -> bool,
}
const _: () = assert!(size_of::<SiftF1TblReaderOps>() == size_of::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>());
pub(crate) static TABLE_READER: SiftF1TblReaderOps = SiftF1TblReaderOps {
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
