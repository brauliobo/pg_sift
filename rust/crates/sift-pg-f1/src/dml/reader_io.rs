use crate::abi::consts::{
    MAX_ALLOC_SIZE, SCV_CODE, SCV_I32, SCV_I64, SIFT_PAGEMASK_WORDS, SIFT_TBL_VER_ALL,
};
use crate::abi::ws::{SiftSrcDictC, SiftSrcLeafBufC, SiftSrcVecC};
use crate::common::host_out;
use crate::core::store_card::SiftSrcLayoutC;
use crate::dml::aux_bulk::path_stats_rs;
use crate::dml::c_prims::{
    CSiftColVecRaw, col_off, dir_off, mcxt_create_default, mcxt_reset, ptr_at, rd_at, rel_off,
    sift_col_bit_test, src_off, wr_at,
};
use crate::dml::core::{refresh_rs, wbuf_page_rs};
use crate::dml::core_orch::{sift_tbl_vers_sb, tbl_rel_impl};
use crate::dml::leaf::{CSiftTblSeg, SIFT_COL_MAX_COLS, SIFT_SB_PAGES, SIFT_SRC_CAL, SIFT_SRC_PAD};
use crate::dml::reader_exec::{SiftF1TblRs, TblPartRs};
use crate::dml::scan::exec::filter_page_vers_rs;
use crate::dml::scan::reader::{
    RsWideDict, sift_rs_f1_reader_exact_share, sift_rs_f1_wide_dict_drop,
    sift_rs_f1_wide_dict_intern, sift_rs_f1_wide_dict_new, sift_rs_f1_wide_dict_view,
};
use crate::dml::seg_layout::{layout_of_rs, pagg_spec_rs};
use crate::pagg::reader_preagg::sift_src_preagg_spec;
use crate::scan::unit::seg::sift_col_unit_stored;
use crate::store_run::sel::{sift_src_vtype_size, sift_srcsel_rows_left};
use crate::table::col::ktab::sift_ktab_spec;
use crate::table::common::{cstr_str, pg_alloc_in, tbl_pg_val, tbl_pg_void};
use crate::table::f2::leaf::{Q_REL_OID, tbl_q};
use crate::tomb::entry::sift_tomb_any;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::{SiftAggGranCounts, SiftColValue, SiftFilter, SiftSrcLayout, SiftSrcPrune};
use sift_abi::handles::{
    SiftCHeadEnt, SiftSrcHist, SiftSrcPreagg, SiftSrcPresence, SiftSrcRollup, SiftSrcRollupNeed,
    SiftSrcStats, SiftSrcUnit, SiftSrcUnitAgg,
};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_col::host::types::SiftColVecC;
#[repr(C)]
struct CSiftSrcBuf {
    data: *mut u8,
    isnull: *mut bool,
    ovf: *mut u64,
}
struct WideDictGuard(*mut RsWideDict);
impl Drop for WideDictGuard {
    fn drop(&mut self) {
        unsafe { sift_rs_f1_wide_dict_drop(self.0) };
    }
}
pub(crate) unsafe extern "C" fn rdr_vis_sb_cb(arg: *mut c_void, sb: u32, pm: *mut u64) {
    let t = unsafe { &*arg.cast::<SiftF1TblRs>() };
    let tomb_ptr = unsafe { ptr_at(t.st.cast(), rel_off::TOMB) };
    let lo_key = u64::from(sb) * (u64::from(SIFT_SB_PAGES) << 16);
    let hi_key = u64::from(sb + 1) * (u64::from(SIFT_SB_PAGES) << 16) - 1;
    let pl = (sb < t.wbuf_lo || sb > t.wbuf_hi)
        && !unsafe { sift_tomb_any(tomb_ptr.cast(), lo_key, hi_key) }
        && unsafe { sift_tbl_vers_sb(t.rel, t.snapshot, t.vers.cast(), sb) } == SIFT_TBL_VER_ALL;
    unsafe {
        sift_pg_base::guard::opt_slice_mut(pm, SIFT_PAGEMASK_WORDS).fill(if pl {
            u64::MAX
        } else {
            0
        });
    }
}
pub(crate) unsafe extern "C" fn rdr_vis_pg_cb(arg: *mut c_void, blk: u32, om: *mut u64) -> c_int {
    unsafe {
        let t = &*arg.cast::<SiftF1TblRs>();
        tbl_pg_val(t.rel, || filter_page_vers_rs(t.rel, &t.ss, blk, om, false))
    }
}
#[allow(clippy::too_many_arguments)]
fn rdr_wide_read_rs(
    t: &mut SiftF1TblRs,
    leaf: usize,
    p: Option<&TblPartRs>,
    v: Option<&CSiftColVecRaw>,
    n: usize,
    dflt: u64,
    dnull: bool,
    vec: *mut SiftSrcVecC,
) -> Result<(), SiftError> {
    let lay_r = unsafe { &*t.lay.cast::<SiftSrcLayoutC>() };
    let lf = unsafe { &opt_slice(lay_r.leaf, lay_r.nleaves.max(0) as usize)[leaf] };
    let attno = lf.attno;
    let desc = crate::table::f2::leaf_fast::relation_desc(t.rel.cast());
    let att_info = crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc.cast())?;
    let attname: *const c_char = att_info.name.cast();
    let b_ptr = t.buf[leaf].as_mut_ptr().cast();
    crate::dml::stor_direct::srcsel_leaf_buf(t.cxt, b_ptr, n as u64)?;
    if t.wcxt[leaf].is_null() {
        t.wcxt[leaf] = mcxt_create_default(t.cxt)?.cast();
    }
    mcxt_reset(t.wcxt[leaf].cast())?;
    let wd_cap = unsafe {
        crate::c::sift_host_limit_get(c"wide_dict_bytes".as_ptr(), MAX_ALLOC_SIZE as i64).max(1)
            as usize
    };
    let wd = WideDictGuard(sift_rs_f1_wide_dict_new(wd_cap));
    let lbuf = unsafe { &*b_ptr.cast::<SiftSrcLeafBufC>() };
    let b_data: *mut u32 = lbuf.data.cast();
    let b_isnull = lbuf.isnull;
    let b_data_sl = unsafe { opt_slice_mut(b_data, n) };
    let b_isnull_sl = unsafe { opt_slice_mut(b_isnull, n) };
    let mut has_null = false;
    let (nd, off, bytes) = {
        let _mcxt = unsafe { PgMcxtGuard::switch(t.wcxt[leaf].cast()) };
        let v_nulls = v.map_or(ptr::null(), |vr| unsafe {
            (&*ptr::from_ref(vr).cast::<SiftColVecC>()).nulls
        });
        let def_p: *const c_void = p.map_or(ptr::null(), |pr| column_def(pr, pr.col[leaf]).cast());
        for i in 0..n {
            let isnull = if v.is_some() {
                !v_nulls.is_null() && unsafe { sift_col_bit_test(v_nulls, i as u32) }
            } else {
                dnull
            };
            b_data_sl[i] = 0;
            b_isnull_sl[i] = u8::from(isnull);
            if isnull {
                has_null = true;
                continue;
            }
            let d = if let Some(vr) = v {
                crate::dml::datum_io::value_out_rs(
                    desc.cast(),
                    attno,
                    def_p,
                    ptr::from_ref(vr).cast(),
                    i as u32,
                )?
            } else {
                dflt
            };
            let det = crate::table::f2::pg::datum_bytes(desc.cast(), d as usize, attno)?;
            let code = host_out(0u32, |output, err| unsafe {
                sift_rs_f1_wide_dict_intern(
                    &mut *wd.0,
                    det.data.cast(),
                    det.length as u32,
                    attname,
                    output,
                    err,
                )
            })?;
            b_data_sl[i] = code;
        }
        let (mut nd, mut roff, mut rbytes, mut nbytes) = (0u32, ptr::null(), ptr::null(), 0usize);
        unsafe { sift_rs_f1_wide_dict_view(&*wd.0, &mut nd, &mut roff, &mut rbytes, &mut nbytes) };
        let off = pg_alloc_in(
            ptr::null_mut(),
            ((nd as usize) + 1) * size_of::<u32>(),
            false,
        )?
        .cast::<u32>();
        unsafe { sift_pg_base::guard::copy_opt(roff, off, (nd as usize) + 1) };
        let bytes = pg_alloc_in(ptr::null_mut(), nbytes.max(1), false)?.cast::<u8>();
        if nbytes > 0 {
            unsafe { sift_pg_base::guard::copy_opt(rbytes, bytes, nbytes) };
        }
        (nd, off, bytes)
    };
    drop(wd);
    unsafe {
        sift_pg_base::zero::zero_slice(b_data.add(n), SIFT_SRC_PAD);
        t.wseq += 1;
        let dp = t.dict[leaf].as_mut_ptr().cast::<SiftSrcDictC>();
        dp.write(SiftSrcDictC {
            id: (0x7000_0000_0000_0000usize + t.wseq as usize) as *const c_void,
            n: nd,
            off,
            bytes: bytes.cast(),
            order: None,
            octx: ptr::null(),
            get: None,
            full: None,
            gctx: ptr::null(),
        });
        vec.write(SiftSrcVecC {
            data: b_data.cast(),
            n: n as i64,
            dict: dp.cast(),
            isnull: if has_null {
                b_isnull.cast()
            } else {
                ptr::null()
            },
            ..Default::default()
        });
    }
    Ok(())
}
fn prep_src_buf(
    cxt: *mut sift_abi::HostMemCtx,
    b_ptr: *mut c_void,
    n: u64,
) -> Result<CSiftSrcBuf, SiftError> {
    crate::dml::stor_direct::srcsel_leaf_buf(cxt, b_ptr.cast(), n)?;
    unsafe {
        Ok(CSiftSrcBuf {
            data: rd_at(b_ptr, src_off::LBUF_DATA),
            isnull: rd_at(b_ptr, src_off::LBUF_ISNULL),
            ovf: rd_at(b_ptr, src_off::LBUF_OVF),
        })
    }
}
pub(crate) unsafe fn unit_part_col<'a>(
    unit: *const c_void,
    leaf: c_int,
) -> Option<(&'a mut TblPartRs, c_int)> {
    let p = unsafe { &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV) };
    let col = p.col[leaf as usize];
    (col >= 0).then_some((p, col))
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_read(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    vec: *mut sift_abi::handles::SiftSrcVec,
) {
    let t = unsafe { &mut *impl_ptr };
    let lf_i = leaf as usize;
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let p_ptr = rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let p = &mut *p_ptr;
            let leaves: *const u8 = rd_at(t.lay, src_off::LAYOUT_LEAF);
            let lf = leaves.add(lf_i * src_off::LEAF_SIZE).cast::<u8>();
            let col = p.col[lf_i];
            if col < 0 {
                let n = rd_at::<u32>(unit, src_off::UNIT_NROW) as usize;
                let path: *const c_void = rd_at(lf, src_off::LEAF_PATH);
                let parent: c_int = rd_at(lf, src_off::LEAF_PARENT);
                let vtype: c_int = rd_at(lf, src_off::LEAF_VTYPE);
                let esz = sift_src_vtype_size[vtype as usize];
                let b_ptr = t.buf[lf_i].as_mut_ptr().cast();
                if !path.is_null() || parent >= 0 {
                    let nw = (n + 63) / 64;
                    crate::dml::stor_direct::srcsel_leaf_buf(t.cxt, b_ptr, n as u64)?;
                    let b_data: *mut u8 = rd_at(b_ptr, src_off::LBUF_DATA);
                    let b_isn: *mut u8 = rd_at(b_ptr, src_off::LBUF_ISNULL);
                    let b_ovf: *mut u64 = rd_at(b_ptr, src_off::LBUF_OVF);
                    sift_pg_base::zero::zero_slice(b_data, (n + SIFT_SRC_PAD) * esz);
                    sift_pg_base::zero::fill_bytes(b_isn, 1, n);
                    sift_pg_base::zero::fill_bytes(b_ovf, 0xFF, nw);
                    if (n & 63) != 0 && nw > 0 {
                        opt_slice_mut(b_ovf, nw)[nw - 1] = (1u64 << (n & 63)) - 1;
                    }
                    let vec_r = &mut *vec.cast::<SiftSrcVecC>();
                    *vec_r = SiftSrcVecC {
                        data: b_data.cast(),
                        isnull: b_isn,
                        ovf: b_ovf,
                        n: n as i64,
                        ..Default::default()
                    };
                    if vtype == SCV_CODE {
                        let ad = t.adict[lf_i].as_mut_ptr().cast::<u8>();
                        if rd_at::<*const c_void>(ad, src_off::DICT_ID).is_null() {
                            let off = pg_alloc_in(t.cxt, 2 * size_of::<u32>(), true)?.cast::<u32>();
                            sift_pg_base::zero::zero_slice(off, 2);
                            let bytes = pg_alloc_in(t.cxt, 1, false)?.cast::<u8>();
                            wr_at(ad, src_off::DICT_ID, ad);
                            wr_at::<u32>(ad, src_off::DICT_N, 0);
                            wr_at(ad, src_off::DICT_OFF, off);
                            wr_at(ad, src_off::DICT_BYTES, bytes);
                        }
                        vec_r.dict = ad.cast();
                    }
                    return Ok(());
                }
                let attno: c_int = rd_at(lf, src_off::LEAF_ATTNO);
                let desc = crate::table::f2::leaf_fast::relation_desc(t.rel.cast());
                let ma = crate::table::f2::pg::missing_attr(desc.cast(), attno)?;
                let d = ma.datum as u64;
                let isn = ma.is_null;
                if rd_at::<bool>(lf, src_off::LEAF_WIDE) {
                    return rdr_wide_read_rs(t, lf_i, None, None, n, d, isn, vec.cast());
                }
                crate::dml::stor_direct::srcsel_leaf_buf(t.cxt, b_ptr, n as u64)?;
                let b_data: *mut u8 = rd_at(b_ptr, src_off::LBUF_DATA);
                let b_isn: *mut u8 = rd_at(b_ptr, src_off::LBUF_ISNULL);
                sift_pg_base::zero::zero_slice(b_data, (n + SIFT_SRC_PAD) * esz);
                let vec_r = &mut *vec.cast::<SiftSrcVecC>();
                *vec_r = SiftSrcVecC {
                    data: b_data.cast(),
                    n: n as i64,
                    ..Default::default()
                };
                if isn {
                    sift_pg_base::zero::fill_bytes(b_isn, 1, n);
                    vec_r.isnull = b_isn;
                } else {
                    let abs_v: i64 = rd_at(t.absent[lf_i].as_ptr(), src_off::CONST_V);
                    let typid: u32 = rd_at(lf, src_off::LEAF_TYPID);
                    for i in 0..n {
                        if vtype == SCV_I32 {
                            ptr::write_unaligned(b_data.cast::<i32>().add(i), abs_v as i32);
                        } else if vtype == SCV_I64 {
                            ptr::write_unaligned(b_data.cast::<i64>().add(i), abs_v);
                        } else if typid == FLOAT4OID {
                            ptr::write_unaligned(
                                b_data.cast::<f64>().add(i),
                                f64::from(f32::from_bits(d as u32)),
                            );
                        } else if typid == FLOAT8OID {
                            ptr::write_unaligned(b_data.cast::<f64>().add(i), f64::from_bits(d));
                        }
                    }
                }
                if vtype == SCV_CODE {
                    let ad = t.adict[lf_i].as_mut_ptr().cast::<u8>();
                    if rd_at::<*const c_void>(ad, src_off::DICT_ID).is_null() {
                        let off = pg_alloc_in(t.cxt, 2 * size_of::<u32>(), true)?.cast::<u32>();
                        sift_pg_base::zero::zero_slice(off, 2);
                        let (len, src_p) = if isn {
                            (0usize, ptr::null())
                        } else {
                            let td = crate::table::f2::pg::packed_data(d as usize)?;
                            (td.length, td.data as *const u8)
                        };
                        let bytes = pg_alloc_in(t.cxt, len + 1, false)?.cast::<u8>();
                        if len > 0 {
                            opt_slice_mut(off, 2)[1] = len as u32;
                            sift_pg_base::guard::copy_opt(src_p, bytes, len);
                        }
                        wr_at(ad, src_off::DICT_ID, ad);
                        wr_at::<u32>(ad, src_off::DICT_N, u32::from(!isn));
                        wr_at(ad, src_off::DICT_OFF, off);
                        wr_at(ad, src_off::DICT_BYTES, bytes);
                    }
                    vec_r.dict = ad.cast();
                }
                return Ok(());
            }
            fn srcsel_read_col(
                sel: &mut [u8],
                unit: *mut crate::abi::ws::SiftColUnitC,
                col: c_int,
            ) -> Result<CSiftColVecRaw, SiftError> {
                let mut v = CSiftColVecRaw::default();
                crate::dml::stor_direct::srcsel_read(
                    i64::from(col),
                    sel.as_mut_ptr().cast(),
                    unit,
                    (&raw mut v).cast(),
                )?;
                Ok(v)
            }
            let nm = cstr_str(lf.byte_add(src_off::LEAF_NAME).cast());
            let b_ptr: *mut c_void = t.buf[lf_i].as_mut_ptr().cast();
            if nm == "#present" {
                let v = srcsel_read_col(&mut t.sel, (&raw mut p.unit).cast(), col)?;
                let vn = v.n as usize;
                crate::dml::stor_direct::srcsel_leaf_buf(t.cxt, b_ptr.cast(), vn as u64)?;
                let b_data: *mut i64 = rd_at(b_ptr, src_off::LBUF_DATA);
                let b_isn: *mut bool = rd_at(b_ptr, src_off::LBUF_ISNULL);
                let v_nulls: *const u64 = rd_at(&raw const v, col_off::VEC_NULLS);
                let b_isn_sl = opt_slice_mut(b_isn, vn);
                let b_data_sl = opt_slice_mut(b_data, vn);
                for i in 0..vn {
                    let isnull = !v_nulls.is_null() && sift_col_bit_test(v_nulls, i as u32);
                    b_isn_sl[i] = isnull;
                    b_data_sl[i] = i64::from(!isnull);
                }
                sift_pg_base::zero::zero_slice(b_data.add(vn), SIFT_SRC_PAD);
                vec.cast::<SiftSrcVecC>().write(SiftSrcVecC {
                    data: b_data.cast(),
                    isnull: if v_nulls.is_null() {
                        ptr::null()
                    } else {
                        b_isn.cast()
                    },
                    n: vn as i64,
                    ..Default::default()
                });
                return Ok(());
            }
            let wide: bool = rd_at(lf, src_off::LEAF_WIDE);
            let compact: bool = rd_at(t.sel.as_ptr(), src_off::SEL_COMPACT);
            if !wide && !compact {
                let lane_n =
                    crate::dml::stor_direct::col_lane_n(i64::from(col), (&raw mut p.unit).cast())?;
                let mut sbuf = prep_src_buf(t.cxt, b_ptr, lane_n)?;
                crate::dml::stor_direct::srcsel_read_lane(
                    i64::from(col),
                    t.sel.as_mut_ptr().cast(),
                    (&raw mut p.unit).cast(),
                    lf.cast(),
                    (&raw mut sbuf).cast(),
                    t.dict[lf_i].as_mut_ptr().cast(),
                    vec.cast(),
                )?;
                return Ok(());
            }
            let mut v = srcsel_read_col(&mut t.sel, (&raw mut p.unit).cast(), col)?;
            let v_dict: *const c_void = rd_at(&raw const v, col_off::COLUMN_VECTOR_DICT_OFFSET);
            if wide && !(t.raw[lf_i] && !v_dict.is_null()) {
                return rdr_wide_read_rs(
                    t,
                    lf_i,
                    Some(p),
                    Some(&v),
                    v.n as usize,
                    0,
                    false,
                    vec.cast(),
                );
            }
            let mut sbuf = prep_src_buf(t.cxt, b_ptr, u64::from(v.n))?;
            crate::dml::stor_direct::srcsel_fill(
                t.sel.as_mut_ptr().cast(),
                lf.cast(),
                (&raw mut v).cast(),
                (&raw mut sbuf).cast(),
                t.dict[lf_i].as_mut_ptr().cast(),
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
    let t = unsafe { &mut *impl_ptr };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let col = p.col[leaf as usize];
            if col < 0 {
                *known = false;
            } else {
                let leaves: *const u8 = rd_at(t.lay, src_off::LAYOUT_LEAF);
                let lf: *const u8 = leaves.add((leaf as usize) * src_off::LEAF_SIZE).cast();
                let typid: u32 = rd_at(lf, src_off::LEAF_TYPID);
                let astext: bool = rd_at(lf, src_off::LEAF_ASTEXT);
                *known = crate::dml::stor_direct::srcsel_filter_types(
                    i64::from(col),
                    t.sel.as_mut_ptr().cast(),
                    p.src,
                    (&raw mut p.unit).cast(),
                    bits.cast(),
                    u64::from(typid),
                    u64::from(astext),
                    u64::from(types),
                )? != 0;
            }
            let nrow: u32 = rd_at(unit, src_off::UNIT_NROW);
            Ok(sift_srcsel_rows_left(bits, nrow))
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_rows(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
) -> c_int {
    let t = unsafe { &*impl_ptr };
    unsafe {
        if rd_at::<bool>(t.sel.as_ptr(), src_off::SEL_COMPACT) {
            return -1;
        }
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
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
    let t = unsafe { &*impl_ptr };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let compact: bool = rd_at(t.sel.as_ptr(), src_off::SEL_COMPACT);
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let col = p.col[leaf as usize];
            if compact || col < 0 {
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
fn column_def(part: &TblPartRs, col: c_int) -> *const u8 {
    unsafe {
        let cols: *const u8 = rd_at(part.schema, col_off::SCHEMA_COLS);
        cols.add(col as usize * col_off::DEF_SIZE)
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_agg(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    agg: *mut SiftSrcUnitAgg,
) -> bool {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(unit.cast(), leaf) else {
                return Ok(false);
            };
            let def = column_def(p, col);
            crate::reader::unit::f1_unit_agg_impl(
                (&raw const p.unit).cast(),
                col,
                &*def.cast(),
                &mut *agg.cast(),
            )
        })
    }
}
fn ensure_hcx(t: &mut SiftF1TblRs) -> Result<*mut c_void, SiftError> {
    if t.hcx.is_null() {
        t.hcx = crate::table::f2::pg::window_context(t.cxt.cast())?.cast();
    }
    mcxt_reset(t.hcx.cast())?;
    Ok(t.hcx)
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_hist(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    dim: c_int,
    need: *const SiftSrcRollupNeed,
    h: *mut SiftSrcHist,
) -> bool {
    let t = unsafe { &mut *impl_ptr };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let lf = dim % SIFT_SRC_CAL;
            let Some((p, col)) = unit_part_col(unit.cast(), lf) else {
                return Ok(false);
            };
            let cols: *const u8 = rd_at(p.schema, col_off::SCHEMA_COLS);
            let def = cols.add((col as usize) * col_off::DEF_SIZE);
            crate::dml::stor_direct::unit_hist(
                p,
                dim - lf + col,
                def,
                hcx.cast(),
                need.cast(),
                t.hdict.as_mut_ptr().cast(),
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
    let t = unsafe { &mut *impl_ptr };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let col = if list < 0 { -1 } else { p.col[list as usize] };
            if list >= 0 && col < 0 {
                return Ok(false);
            }
            crate::dml::stor_direct::unit_rollup(
                p,
                col,
                hcx.cast(),
                need.cast(),
                t.rdict.as_mut_ptr().cast(),
                r.cast(),
            )
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_presence(
    impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    leaf: c_int,
    pr: *mut SiftSrcPresence,
) -> bool {
    let t = unsafe { &mut *impl_ptr };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let Some((p, col)) = unit_part_col(unit.cast(), leaf) else {
                return Ok(false);
            };
            crate::reader::unit::f1_unit_presence_impl(
                (&raw const p.unit).cast(),
                col,
                hcx.cast(),
                pr.cast(),
            )
        })
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_unit_seg(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
) -> *const sift_pg_col::host::types::SiftColSegmentC {
    unsafe {
        let p = &*rd_at::<*const TblPartRs>(unit, src_off::UNIT_PRIV);
        let mut seg = ptr::null_mut();
        let mut u = 0u32;
        if sift_col_unit_stored((&raw const p.unit).cast(), &mut seg, &mut u) {
            seg
        } else {
            ptr::null()
        }
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_rdr_seg_hist(
    _impl_ptr: *mut SiftF1TblRs,
    unit: *const SiftSrcUnit,
    dim: c_int,
    h: *mut SiftSrcHist,
) -> bool {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(unit.cast(), dim) else {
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
pub(crate) unsafe extern "C" fn sift_f1_tbl_preagg(
    rel: *mut sift_abi::HostRel,
    pa: *mut SiftSrcPreagg,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel_impl(rel)?;
            let l = layout_of_rs(rel, st.cast())?;
            let schema = (&*l).schema;
            let mut sp = vec![0u8; 3512];
            pagg_spec_rs(rel, schema.cast(), sp.as_mut_ptr().cast())?;
            sift_ktab_spec(schema.cast(), sp.as_mut_ptr().cast());
            sift_src_preagg_spec(sp.as_ptr().cast(), pa.cast());
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_stats(
    rel: *mut sift_abi::HostRel,
    out_st: *mut SiftSrcStats,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let tr = tbl_rel_impl(rel)?;
            refresh_rs(rel, tr.cast())?;
            let l = layout_of_rs(rel, tr.cast())?;
            let cur = (&*l).schema;
            let nwbuf = rd_at::<c_int>(tr, rel_off::NWBUF).max(0) as usize;
            let wbuf: *mut CSiftTblSeg = rd_at(tr, rel_off::WBUF);
            let vcaps: Vec<u32> = opt_slice(wbuf, nwbuf).iter().map(|s| s.vcap).collect();
            let dir: *const c_void = rd_at(tr, rel_off::DIR);
            let next_vb: u64 = rd_at(dir, dir_off::META_NEXT_VB);
            let nunits = (next_vb / u64::from(SIFT_SB_PAGES) + 1) as f64;
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0);
            let tab = crate::table::f2::pg::tuple_stats(rel, relid as u32)?;
            let dead = f64::from_bits(tab.dead.to_bits());
            let nrows = f64::from_bits(tab.tuples.to_bits()).max(0.0);
            sift_pg_base::zero::zero_slice(out_st.cast::<u8>(), src_off::STATS_SIZE);
            wr_at::<f64>(out_st, src_off::STATS_NROWS, nrows);
            wr_at::<f64>(out_st, src_off::STATS_NUNITS, nunits);
            wr_at::<f64>(out_st, src_off::STATS_ALLVIS, 1.0);
            let exact_frac = sift_rs_f1_reader_exact_share(
                if vcaps.is_empty() {
                    ptr::null()
                } else {
                    vcaps.as_ptr()
                },
                nwbuf as c_int,
                dead,
                nunits,
                u64::from(SIFT_SB_PAGES),
            );
            refresh_rs(rel, tr.cast())?;
            let nwbuf2 = rd_at::<c_int>(tr, rel_off::NWBUF).max(0) as usize;
            let wbuf2: *mut CSiftTblSeg = rd_at(tr, rel_off::WBUF);
            let mut pages = 0.0f64;
            for seg in opt_slice_mut(wbuf2, nwbuf2) {
                seg.npages = 0;
                let _ = wbuf_page_rs(rel, seg, 0)?;
                pages += f64::from(seg.npages);
            }
            let nblks = (crate::table::f2::pg::blocks(rel)? as u64).max(1) as f64;
            wr_at::<f64>(out_st, src_off::STATS_EXACT_FRAC, exact_frac);
            wr_at::<f64>(out_st, src_off::STATS_ROW_FRAC, (pages / nblks).min(1.0));
            let mut ls_buf = vec![0u8; SIFT_COL_MAX_COLS * col_off::LEAF_STATS_SIZE];
            let mut wovf = [false; SIFT_COL_MAX_COLS];
            let mut wjnull = [false; SIFT_COL_MAX_COLS];
            path_stats_rs(
                rel,
                tr.cast(),
                ls_buf.as_mut_ptr().cast(),
                wovf.as_mut_ptr(),
                wjnull.as_mut_ptr(),
            )?;
            let ncols = rd_at::<c_int>(cur, col_off::SCHEMA_NCOLS);
            let nleaves = (ncols - 1).max(0) as usize;
            let cols: *mut c_void = rd_at(cur, col_off::SCHEMA_COLS);
            crate::dml::stor_direct::leaf_stats(
                nleaves as i64,
                cols.cast(),
                ls_buf.as_mut_ptr().cast(),
                wovf.as_mut_ptr().cast(),
                wjnull.as_mut_ptr().cast(),
                out_st.cast(),
            )?;
            let nd_base: *mut f64 = out_st.byte_add(src_off::STATS_NDISTINCT).cast();
            let nd_sl = opt_slice_mut(nd_base, nleaves.min(128));
            for (i, slot) in nd_sl.iter_mut().enumerate() {
                let def = cols.cast::<u8>().add(i * col_off::DEF_SIZE);
                let attno: i16 = rd_at(def, col_off::DEF_ATTNO);
                let path: *const c_char = rd_at(def, col_off::DEF_PATH);
                if attno > 0 && !path.is_null() && *path != 0 {
                    continue;
                }
                let st_a = crate::table::f2::pg::distinct_stats(relid as u32, attno)?;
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
    layout: unsafe extern "C" fn(*mut sift_abi::HostRel) -> *mut SiftSrcLayout,
    stats: unsafe extern "C" fn(*mut sift_abi::HostRel, *mut SiftSrcStats),
    preagg: unsafe extern "C" fn(*mut sift_abi::HostRel, *mut SiftSrcPreagg),
    key_leaf: Option<unsafe extern "C" fn(*mut sift_abi::HostRel) -> c_int>,
    open: unsafe extern "C" fn(
        *mut sift_abi::HostRel,
        *mut sift_abi::HostRel,
        *mut sift_abi::HostSnap,
        *mut sift_abi::HostMemCtx,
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
    zone: Option<
        unsafe extern "C" fn(
            *mut SiftF1TblRs,
            *const SiftSrcUnit,
            c_int,
            *mut sift_abi::handles::SiftSrcZone,
        ),
    >,
    live: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, *mut u64),
    vet_needed: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit) -> bool,
    vet: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, *mut u64),
    filter_types: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        u32,
        *mut u64,
        *mut bool,
    ) -> bool,
    read: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        *mut sift_abi::handles::SiftSrcVec,
    ),
    dict_match: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        c_int,
        *const SiftColValue,
        *mut u64,
    ) -> bool,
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
    unit_head: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        bool,
        u32,
        *mut SiftCHeadEnt,
    ) -> bool,
    unit_rows: unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit) -> c_int,
    unit_agg: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        *mut SiftSrcUnitAgg,
    ) -> bool,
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
    unit_presence: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
        c_int,
        *mut SiftSrcPresence,
    ) -> bool,
    unit_seg: unsafe extern "C" fn(
        *mut SiftF1TblRs,
        *const SiftSrcUnit,
    ) -> *const sift_pg_col::host::types::SiftColSegmentC,
    super_fn: Option<unsafe extern "C" fn(*mut SiftF1TblRs, bool)>,
    split: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit)>,
    unit_except: Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int) -> bool>,
    unit_keeps_except:
        Option<unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int) -> bool>,
    unit_hll: Option<
        unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut *const u8) -> bool,
    >,
    unit_bridge: Option<
        unsafe extern "C" fn(
            *mut SiftF1TblRs,
            *const SiftSrcUnit,
            *const sift_abi::handles::SiftTidBridge,
        ) -> bool,
    >,
    seg_count: Option<
        unsafe extern "C" fn(
            *mut SiftF1TblRs,
            *const SiftSrcUnit,
            c_int,
            c_int,
            *const SiftColValue,
            *mut u64,
        ) -> bool,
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
            *mut sift_abi::HostMemCtx,
            *mut u64,
            *mut *mut sift_abi::PgBitmapset,
        ) -> bool,
    >,
    seg_hist:
        unsafe extern "C" fn(*mut SiftF1TblRs, *const SiftSrcUnit, c_int, *mut SiftSrcHist) -> bool,
}
const _: () = assert!(
    core::mem::size_of::<SiftF1TblReaderOps>()
        == core::mem::size_of::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>()
);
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
