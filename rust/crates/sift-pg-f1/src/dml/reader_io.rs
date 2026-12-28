use crate::abi::consts::{
    MAX_ALLOC_SIZE, SCV_CODE, SCV_I32, SCV_I64, SIFT_PAGEMASK_WORDS, SIFT_TBL_VER_ALL,
};
use crate::abi::ws::SiftSrcVecC;
use crate::common::host_out;
use crate::dml::aux_bulk::path_stats_rs;
use crate::dml::c_prims::{
    CSiftColVecRaw, MemoryContextSwitchTo, col_off, dir_off, mcxt_create_default, mcxt_reset,
    ptr_at, rd_at, rel_off, sift_col_bit_test, src_off, wr_at,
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
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_host::SiftError;
#[repr(C)]
struct CSiftSrcBuf {
    data: *mut c_void,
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
    unsafe {
        let t = &*arg.cast::<SiftF1TblRs>();
        let tomb_ptr = ptr_at(t.st.cast(), rel_off::TOMB);
        let lo_key = u64::from(sb) * (u64::from(SIFT_SB_PAGES) << 16);
        let hi_key = u64::from(sb + 1) * (u64::from(SIFT_SB_PAGES) << 16) - 1;
        let pl = (sb < t.wbuf_lo || sb > t.wbuf_hi)
            && !sift_tomb_any(tomb_ptr.cast(), lo_key, hi_key)
            && sift_tbl_vers_sb(t.rel, t.snapshot, t.vers, sb) == SIFT_TBL_VER_ALL;
        ptr::write_bytes(pm, if pl { 0xFF } else { 0 }, SIFT_PAGEMASK_WORDS);
    }
}
pub(crate) unsafe extern "C" fn rdr_vis_pg_cb(arg: *mut c_void, blk: u32, om: *mut u64) -> c_int {
    unsafe {
        let t = &*arg.cast::<SiftF1TblRs>();
        tbl_pg_val(t.rel, || filter_page_vers_rs(t.rel, &t.ss, blk, om, false))
    }
}
struct RdrWideReadRsArgs<'a0, 'a1, 'a2> {
    t: &'a0 mut SiftF1TblRs,
    leaf: usize,
    p: Option<&'a1 TblPartRs>,
    v: Option<&'a2 CSiftColVecRaw>,
    n: usize,
    dflt: u64,
    dnull: bool,
    vec: *mut c_void,
}
fn rdr_wide_read_rs(
    RdrWideReadRsArgs {
        t,
        leaf,
        p,
        v,
        n,
        dflt,
        dnull,
        vec,
    }: RdrWideReadRsArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    let leaves: *const u8 = unsafe { rd_at(t.lay, src_off::LAYOUT_LEAF) };
    let lf = unsafe { leaves.add(leaf * src_off::LEAF_SIZE).cast::<c_void>() };
    let attno: c_int = unsafe { rd_at(lf, src_off::LEAF_ATTNO) };
    let desc = crate::table::f2::leaf_fast::relation_desc(t.rel.cast());
    let att_info = crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc)?;
    let attname: *const c_char = att_info.name.cast();
    let b_ptr = t.buf[leaf].as_mut_ptr().cast::<c_void>();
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
    let b_data: *mut u32 = unsafe { rd_at(b_ptr, src_off::LBUF_DATA) };
    let b_isnull: *mut bool = unsafe { rd_at(b_ptr, src_off::LBUF_ISNULL) };
    let mut has_null = false;
    let old = unsafe { MemoryContextSwitchTo(t.wcxt[leaf].cast()) };
    let res: Result<(u32, *mut u32, *mut u8), SiftError> = (|| {
        let v_nulls: *const u64 = v.map_or(ptr::null(), |vr| unsafe {
            rd_at(vr as *const CSiftColVecRaw, col_off::VEC_NULLS)
        });
        let def_p: *const c_void = p.map_or(ptr::null(), |pr| column_def(pr, pr.col[leaf]).cast());
        for i in 0..n {
            let isnull = if v.is_some() {
                !v_nulls.is_null() && unsafe { sift_col_bit_test(v_nulls, i as u32) }
            } else {
                dnull
            };
            unsafe {
                *b_data.add(i) = 0;
                *b_isnull.add(i) = isnull;
            }
            if isnull {
                has_null = true;
                continue;
            }
            let d = if let Some(vr) = v {
                crate::dml::datum_io::value_out_rs(
                    desc,
                    attno,
                    def_p,
                    (vr as *const CSiftColVecRaw).cast(),
                    i as u32,
                )?
            } else {
                dflt
            };
            let det = crate::table::f2::pg::datum_bytes(desc, d as usize, attno)?;
            let img = det.data as *const u8;
            let len = det.length as u32;
            let code = host_out(0u32, |output, err| unsafe {
                sift_rs_f1_wide_dict_intern(&mut *wd.0, img, len, attname, output, err)
            })?;
            unsafe { *b_data.add(i) = code };
        }
        let mut nd = 0u32;
        let mut roff = ptr::null();
        let mut rbytes = ptr::null();
        let mut nbytes = 0usize;
        unsafe { sift_rs_f1_wide_dict_view(&*wd.0, &mut nd, &mut roff, &mut rbytes, &mut nbytes) };
        let off = pg_alloc_in(
            ptr::null_mut(),
            ((nd as usize) + 1) * size_of::<u32>(),
            false,
        )?
        .cast::<u32>();
        unsafe { ptr::copy_nonoverlapping(roff, off, (nd as usize) + 1) };
        let bytes = pg_alloc_in(ptr::null_mut(), nbytes.max(1), false)?.cast::<u8>();
        if nbytes > 0 {
            unsafe { ptr::copy_nonoverlapping(rbytes, bytes, nbytes) };
        }
        Ok((nd, off, bytes))
    })();
    unsafe { MemoryContextSwitchTo(old) };
    drop(wd);
    let (nd, off, bytes) = res?;
    unsafe {
        ptr::write_bytes(b_data.add(n), 0, SIFT_SRC_PAD);
        t.wseq += 1;
        let dp = t.dict[leaf].as_mut_ptr().cast::<c_void>();
        ptr::write_bytes(dp.cast::<u8>(), 0, src_off::DICT_SIZE);
        wr_at::<*const c_void>(
            dp,
            src_off::DICT_ID,
            (0x7000_0000_0000_0000usize + t.wseq as usize) as *const c_void,
        );
        wr_at::<u32>(dp, src_off::DICT_N, nd);
        wr_at::<*mut u32>(dp, src_off::DICT_OFF, off);
        wr_at::<*mut u8>(dp, src_off::DICT_BYTES, bytes);
        vec.cast::<SiftSrcVecC>().write(SiftSrcVecC {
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
    crate::dml::stor_direct::srcsel_leaf_buf(cxt, b_ptr, n)?;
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
pub unsafe extern "C" fn sift_f1_tbl_read(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    vec: *mut c_void,
) {
    unsafe {
        let t = &mut *impl_ptr.cast::<SiftF1TblRs>();
        let lf_i = leaf as usize;
        tbl_pg_void(ptr::null_mut(), || {
            let p_ptr = rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let p = &mut *p_ptr;
            let leaves: *const u8 = rd_at(t.lay, src_off::LAYOUT_LEAF);
            let lf = leaves.add(lf_i * src_off::LEAF_SIZE).cast::<c_void>();
            let col = p.col[lf_i];
            if col < 0 {
                let n = rd_at::<u32>(unit, src_off::UNIT_NROW) as usize;
                let path: *const c_void = rd_at(lf, src_off::LEAF_PATH);
                let parent: c_int = rd_at(lf, src_off::LEAF_PARENT);
                let vtype: c_int = rd_at(lf, src_off::LEAF_VTYPE);
                let esz = sift_src_vtype_size[vtype as usize];
                let b_ptr = t.buf[lf_i].as_mut_ptr().cast::<c_void>();
                if !path.is_null() || parent >= 0 {
                    let nw = (n + 63) / 64;
                    crate::dml::stor_direct::srcsel_leaf_buf(t.cxt, b_ptr, n as u64)?;
                    let b_data: *mut u8 = rd_at(b_ptr, src_off::LBUF_DATA);
                    let b_isn: *mut u8 = rd_at(b_ptr, src_off::LBUF_ISNULL);
                    let b_ovf: *mut u64 = rd_at(b_ptr, src_off::LBUF_OVF);
                    ptr::write_bytes(b_data, 0, (n + SIFT_SRC_PAD) * esz);
                    ptr::write_bytes(b_isn, 1, n);
                    ptr::write_bytes(b_ovf, 0xFF, nw);
                    if (n & 63) != 0 && nw > 0 {
                        *b_ovf.add(nw - 1) = (1u64 << (n & 63)) - 1;
                    }
                    let vec = vec.cast::<SiftSrcVecC>();
                    vec.write(SiftSrcVecC {
                        data: b_data.cast(),
                        isnull: b_isn,
                        ovf: b_ovf,
                        n: n as i64,
                        ..Default::default()
                    });
                    if vtype == SCV_CODE {
                        let ad = t.adict[lf_i].as_mut_ptr().cast::<c_void>();
                        if rd_at::<*const c_void>(ad, src_off::DICT_ID).is_null() {
                            let off = pg_alloc_in(t.cxt, 2 * size_of::<u32>(), true)?.cast::<u32>();
                            ptr::write_bytes(off, 0, 2);
                            let bytes = pg_alloc_in(t.cxt, 1, false)?.cast::<u8>();
                            wr_at(ad, src_off::DICT_ID, ad);
                            wr_at::<u32>(ad, src_off::DICT_N, 0);
                            wr_at(ad, src_off::DICT_OFF, off);
                            wr_at(ad, src_off::DICT_BYTES, bytes);
                        }
                        (*vec).dict = ad.cast();
                    }
                    return Ok(());
                }
                let attno: c_int = rd_at(lf, src_off::LEAF_ATTNO);
                let desc = crate::table::f2::leaf_fast::relation_desc(t.rel.cast());
                let ma = crate::table::f2::pg::missing_attr(desc, attno)?;
                let (d, isn) = (ma.datum as u64, ma.is_null);
                if rd_at::<bool>(lf, src_off::LEAF_WIDE) {
                    return rdr_wide_read_rs(RdrWideReadRsArgs {
                        t,
                        leaf: lf_i,
                        p: None,
                        v: None,
                        n,
                        dflt: d,
                        dnull: isn,
                        vec,
                    });
                }
                crate::dml::stor_direct::srcsel_leaf_buf(t.cxt, b_ptr, n as u64)?;
                let b_data: *mut u8 = rd_at(b_ptr, src_off::LBUF_DATA);
                let b_isn: *mut u8 = rd_at(b_ptr, src_off::LBUF_ISNULL);
                ptr::write_bytes(b_data, 0, (n + SIFT_SRC_PAD) * esz);
                let vec = vec.cast::<SiftSrcVecC>();
                vec.write(SiftSrcVecC {
                    data: b_data.cast(),
                    n: n as i64,
                    ..Default::default()
                });
                if isn {
                    ptr::write_bytes(b_isn, 1, n);
                    (*vec).isnull = b_isn;
                } else {
                    let abs_v: i64 = rd_at(t.absent[lf_i].as_ptr(), src_off::CONST_V);
                    let typid: u32 = rd_at(lf, src_off::LEAF_TYPID);
                    for i in 0..n {
                        if vtype == SCV_I32 {
                            *b_data.cast::<i32>().add(i) = abs_v as i32;
                        } else if vtype == SCV_I64 {
                            *b_data.cast::<i64>().add(i) = abs_v;
                        } else if typid == FLOAT4OID {
                            *b_data.cast::<f64>().add(i) = f64::from(f32::from_bits(d as u32));
                        } else if typid == FLOAT8OID {
                            *b_data.cast::<f64>().add(i) = f64::from_bits(d);
                        }
                    }
                }
                if vtype == SCV_CODE {
                    let ad = t.adict[lf_i].as_mut_ptr().cast::<c_void>();
                    if rd_at::<*const c_void>(ad, src_off::DICT_ID).is_null() {
                        let off = pg_alloc_in(t.cxt, 2 * size_of::<u32>(), true)?.cast::<u32>();
                        ptr::write_bytes(off, 0, 2);
                        let (len, src_p) = if isn {
                            (0usize, ptr::null())
                        } else {
                            let td = crate::table::f2::pg::packed_data(d as usize)?;
                            (td.length, td.data as *const u8)
                        };
                        let bytes = pg_alloc_in(t.cxt, len + 1, false)?.cast::<u8>();
                        if len > 0 {
                            *off.add(1) = len as u32;
                            ptr::copy_nonoverlapping(src_p, bytes, len);
                        }
                        wr_at(ad, src_off::DICT_ID, ad);
                        wr_at::<u32>(ad, src_off::DICT_N, u32::from(!isn));
                        wr_at(ad, src_off::DICT_OFF, off);
                        wr_at(ad, src_off::DICT_BYTES, bytes);
                    }
                    (*vec).dict = ad.cast();
                }
                return Ok(());
            }
            fn srcsel_read_col(
                sel: &mut [u8],
                unit: *mut c_void,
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
            let b_ptr = t.buf[lf_i].as_mut_ptr().cast::<c_void>();
            if nm == "#present" {
                let v = srcsel_read_col(&mut t.sel, (&raw mut p.unit).cast(), col)?;
                let vn = v.n as usize;
                crate::dml::stor_direct::srcsel_leaf_buf(t.cxt, b_ptr, vn as u64)?;
                let b_data: *mut i64 = rd_at(b_ptr, src_off::LBUF_DATA);
                let b_isn: *mut bool = rd_at(b_ptr, src_off::LBUF_ISNULL);
                let v_nulls: *const u64 = rd_at(&raw const v, col_off::VEC_NULLS);
                for i in 0..vn {
                    let isnull = !v_nulls.is_null() && sift_col_bit_test(v_nulls, i as u32);
                    *b_isn.add(i) = isnull;
                    *b_data.add(i) = i64::from(!isnull);
                }
                ptr::write_bytes(b_data.add(vn), 0, SIFT_SRC_PAD);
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
                    lf.cast_mut(),
                    (&raw mut sbuf).cast(),
                    t.dict[lf_i].as_mut_ptr().cast(),
                    vec,
                )?;
                return Ok(());
            }
            let mut v = srcsel_read_col(&mut t.sel, (&raw mut p.unit).cast(), col)?;
            let v_dict: *const c_void = rd_at(&raw const v, col_off::COLUMN_VECTOR_DICT_OFFSET);
            if wide && !(t.raw[lf_i] && !v_dict.is_null()) {
                return rdr_wide_read_rs(RdrWideReadRsArgs {
                    t,
                    leaf: lf_i,
                    p: Some(p),
                    v: Some(&v),
                    n: v.n as usize,
                    dflt: 0,
                    dnull: false,
                    vec,
                });
            }
            let mut sbuf = prep_src_buf(t.cxt, b_ptr, u64::from(v.n))?;
            crate::dml::stor_direct::srcsel_fill(
                t.sel.as_mut_ptr().cast(),
                lf.cast_mut(),
                (&raw mut v).cast(),
                (&raw mut sbuf).cast(),
                t.dict[lf_i].as_mut_ptr().cast(),
                vec,
            )?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_rdr_filter_types(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
) -> bool {
    unsafe {
        let t = &mut *impl_ptr.cast::<SiftF1TblRs>();
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let col = p.col[leaf as usize];
            if col < 0 {
                *known = false;
            } else {
                let leaves: *const u8 = rd_at(t.lay, src_off::LAYOUT_LEAF);
                let lf = leaves
                    .add((leaf as usize) * src_off::LEAF_SIZE)
                    .cast::<c_void>();
                let typid: u32 = rd_at(lf, src_off::LEAF_TYPID);
                let astext: bool = rd_at(lf, src_off::LEAF_ASTEXT);
                *known = crate::dml::stor_direct::srcsel_filter_types(
                    crate::dml::stor_direct::SrcselFilterTypesArgs {
                        col: i64::from(col),
                        a: t.sel.as_mut_ptr().cast(),
                        cs: p.src,
                        cu: (&raw mut p.unit).cast(),
                        bits: bits.cast(),
                        typid: u64::from(typid),
                        astext: u64::from(astext),
                        types: u64::from(types),
                    },
                )? != 0;
            }
            let nrow: u32 = rd_at(unit, src_off::UNIT_NROW);
            Ok(sift_srcsel_rows_left(bits, nrow))
        })
    }
}
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_rows(
    impl_ptr: *mut c_void,
    unit: *const c_void,
) -> c_int {
    unsafe {
        let t = &*impl_ptr.cast::<SiftF1TblRs>();
        if rd_at::<bool>(t.sel.as_ptr(), src_off::SEL_COMPACT) {
            return -1;
        }
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            Ok(crate::dml::stor_direct::f1_unit_rows((&raw mut p.unit).cast())? as i32)
        })
    }
}
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_head(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    desc: bool,
    want: u32,
    out: *mut c_void,
) -> bool {
    unsafe {
        let t = &*impl_ptr.cast::<SiftF1TblRs>();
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
                out,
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
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_agg(
    _impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    agg: *mut c_void,
) -> bool {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(unit, leaf) else {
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
        t.hcx = crate::table::f2::pg::window_context(t.cxt.cast())?;
    }
    mcxt_reset(t.hcx.cast())?;
    Ok(t.hcx)
}
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_hist(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    dim: c_int,
    need: *const c_void,
    h: *mut c_void,
) -> bool {
    unsafe {
        let t = &mut *impl_ptr.cast::<SiftF1TblRs>();
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let lf = dim % SIFT_SRC_CAL;
            let Some((p, col)) = unit_part_col(unit, lf) else {
                return Ok(false);
            };
            let cols: *const u8 = rd_at(p.schema, col_off::SCHEMA_COLS);
            let def = cols.add((col as usize) * col_off::DEF_SIZE);
            crate::dml::stor_direct::unit_hist(
                p,
                dim - lf + col,
                def,
                hcx.cast(),
                need,
                t.hdict.as_mut_ptr().cast(),
                h,
            )
        })
    }
}
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_rollup(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    list: c_int,
    need: *const c_void,
    r: *mut c_void,
) -> bool {
    unsafe {
        let t = &mut *impl_ptr.cast::<SiftF1TblRs>();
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
                need,
                t.rdict.as_mut_ptr().cast(),
                r,
            )
        })
    }
}
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_presence(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    pr: *mut c_void,
) -> bool {
    unsafe {
        let t = &mut *impl_ptr.cast::<SiftF1TblRs>();
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let Some((p, col)) = unit_part_col(unit, leaf) else {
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
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_seg(
    _impl_ptr: *mut c_void,
    unit: *const c_void,
) -> *const sift_pg_col::host::types::SiftColSegmentC {
    unsafe {
        let p = &*rd_at::<*const TblPartRs>(unit, src_off::UNIT_PRIV);
        let (mut seg, mut u) = (ptr::null_mut(), 0u32);
        if sift_col_unit_stored((&raw const p.unit).cast(), &mut seg, &mut u) {
            seg
        } else {
            ptr::null()
        }
    }
}
pub unsafe extern "C" fn sift_rs_f1_rdr_seg_hist(
    _impl_ptr: *mut c_void,
    unit: *const c_void,
    dim: c_int,
    h: *mut c_void,
) -> bool {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let Some((p, col)) = unit_part_col(unit, dim) else {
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
pub unsafe extern "C" fn sift_f1_tbl_preagg(rel: *mut sift_abi::HostRel, pa: *mut c_void) {
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel_impl(rel)?;
            let l = layout_of_rs(rel, st.cast())?;
            let schema = (*l).schema;
            let mut sp = vec![0u8; 3512];
            pagg_spec_rs(rel, schema, sp.as_mut_ptr().cast())?;
            sift_ktab_spec(schema.cast(), sp.as_mut_ptr().cast());
            sift_src_preagg_spec(sp.as_ptr().cast(), pa.cast());
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_f1_tbl_stats(rel: *mut sift_abi::HostRel, out_st: *mut c_void) {
    unsafe {
        tbl_pg_void(rel, || {
            let tr = tbl_rel_impl(rel)?;
            refresh_rs(rel, tr.cast())?;
            let l = layout_of_rs(rel, tr.cast())?;
            let cur = (*l).schema;
            let nwbuf = rd_at::<c_int>(tr, rel_off::NWBUF).max(0) as usize;
            let wbuf: *mut CSiftTblSeg = rd_at(tr, rel_off::WBUF);
            let mut vcaps = Vec::with_capacity(nwbuf);
            for i in 0..nwbuf {
                vcaps.push((*wbuf.add(i)).vcap);
            }
            let dir: *const c_void = rd_at(tr, rel_off::DIR);
            let next_vb: u64 = rd_at(dir, dir_off::META_NEXT_VB);
            let nunits = (next_vb / u64::from(SIFT_SB_PAGES) + 1) as f64;
            let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0);
            let tab = crate::table::f2::pg::tuple_stats(rel, relid as u32)?;
            let dead = f64::from_bits(tab.dead.to_bits());
            let nrows = f64::from_bits(tab.tuples.to_bits()).max(0.0);
            ptr::write_bytes(out_st.cast::<u8>(), 0, src_off::STATS_SIZE);
            wr_at::<f64>(out_st, src_off::STATS_NROWS, nrows);
            wr_at::<f64>(out_st, src_off::STATS_NUNITS, nunits);
            wr_at::<f64>(out_st, src_off::STATS_ALLVIS, 1.0);
            let exact_frac = sift_rs_f1_reader_exact_share(
                if vcaps.is_empty() {
                    ptr::null()
                } else {
                    vcaps.as_ptr()
                },
                nwbuf as i32,
                dead,
                nunits,
                u64::from(SIFT_SB_PAGES),
            );
            refresh_rs(rel, tr.cast())?;
            let nwbuf2 = rd_at::<c_int>(tr, rel_off::NWBUF).max(0) as usize;
            let wbuf2: *mut CSiftTblSeg = rd_at(tr, rel_off::WBUF);
            let mut pages = 0.0f64;
            for i in 0..nwbuf2 {
                let seg = wbuf2.add(i);
                (*seg).npages = 0;
                let _ = wbuf_page_rs(rel, seg, 0)?;
                pages += f64::from((*seg).npages);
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
                cols,
                ls_buf.as_mut_ptr().cast(),
                wovf.as_mut_ptr().cast(),
                wjnull.as_mut_ptr().cast(),
                out_st,
            )?;
            let nd_base = out_st.byte_add(src_off::STATS_NDISTINCT).cast::<f64>();
            for i in 0..nleaves.min(128) {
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
                    *nd_base.add(i) = nd;
                }
            }
            Ok(())
        });
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftF1TblReaderOps([*const c_void; 41]);
unsafe impl Sync for SiftF1TblReaderOps {}
const _: () = assert!(
    core::mem::size_of::<SiftF1TblReaderOps>()
        == core::mem::size_of::<crate::leaf::reader_vtables::SiftF1ReaderOpsC>()
);
#[unsafe(no_mangle)]
pub static sift_f1_tbl_reader: SiftF1TblReaderOps = SiftF1TblReaderOps([
    super::reader_exec::sift_f1_tbl_layout as *const c_void,
    sift_f1_tbl_stats as *const c_void,
    sift_f1_tbl_preagg as *const c_void,
    ptr::null(),
    super::reader_exec::sift_rs_f1_rdr_open as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_view_size as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_view_export as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_close as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_pruned as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_source_layout as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_nsb as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_select as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_begin as *const c_void,
    ptr::null(),
    super::reader_exec::sift_rs_f1_rdr_next as *const c_void,
    ptr::null(),
    super::reader_exec::sift_rs_f1_rdr_live as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_vet_needed as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_vet as *const c_void,
    sift_rs_f1_rdr_filter_types as *const c_void,
    sift_f1_tbl_read as *const c_void,
    super::reader_exec::sift_f1_tbl_dict_match as *const c_void,
    super::reader_exec::sift_f1_tbl_filter_text as *const c_void,
    super::reader_exec::sift_rs_f1_rdr_tids as *const c_void,
    sift_rs_f1_rdr_unit_head as *const c_void,
    sift_rs_f1_rdr_unit_rows as *const c_void,
    sift_rs_f1_rdr_unit_agg as *const c_void,
    sift_rs_f1_rdr_unit_hist as *const c_void,
    sift_rs_f1_rdr_unit_rollup as *const c_void,
    sift_rs_f1_rdr_unit_presence as *const c_void,
    sift_rs_f1_rdr_unit_seg as *const c_void,
    ptr::null(),
    ptr::null(),
    ptr::null(),
    ptr::null(),
    ptr::null(),
    ptr::null(),
    ptr::null(),
    ptr::null(),
    ptr::null(),
    sift_rs_f1_rdr_seg_hist as *const c_void,
]);
