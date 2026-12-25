//! Pure Rust Format 1 reader column-vector read, wide-dict interning (zero C `PG_TRY`),
//! and visibility callbacks (`rdr_vis_sb_cb`, `rdr_vis_pg_cb`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_host::SiftError;

use crate::am_table_ffi::f1_ktab::sift_ktab_spec;
use crate::f1_tbl_dml_ffi::f1_aux_bulk::path_stats_rs;
use crate::f1_tbl_dml_ffi::f1_c_prims::{
    CSiftColVecRaw, MemoryContextSwitchTo, col_off, dir_off, f1_buf, f1_stor_b, f1_tup, f1_xact,
    mcxt_create_default, mcxt_reset, ptr_at, rd_at, rel_off, sift_col_bit_test, src_off, wr_at,
};
use crate::f1_tbl_dml_ffi::f1_core_ops::{refresh_rs, wbuf_page_rs};
use crate::f1_tbl_dml_ffi::f1_core_orch::{sift_tbl_vers_sb, tbl_rel_impl};
use crate::f1_tbl_dml_ffi::f1_leaf::{
    CSiftTblSeg, SIFT_COL_MAX_COLS, SIFT_SB_PAGES, SIFT_SRC_CAL, SIFT_SRC_PAD,
};
use crate::f1_tbl_dml_ffi::f1_reader_exec::{SiftF1TblRs, TblPartRs};
use crate::f1_tbl_dml_ffi::f1_scan_exec::filter_page_vers_rs;
use crate::f1_tbl_dml_ffi::f1_seg_layout::{layout_of_rs, pagg_spec_rs};
use crate::flip2_f1::reader_preagg::sift_src_preagg_spec;
use crate::guard::host_try;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_any;
use crate::r3_f1_ct_ffi::tbl_scan_reader::{
    RsWideDict, sift_rs_f1_reader_exact_share, sift_rs_f1_wide_dict_drop,
    sift_rs_f1_wide_dict_intern, sift_rs_f1_wide_dict_new, sift_rs_f1_wide_dict_view,
};
use crate::r3_f1_ws_ffi::scan::unit::seg::sift_col_unit_stored;
use crate::r3_f1_ws_ffi::src_sel::{sift_src_vtype_size, sift_srcsel_rows_left};
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_OID, tbl_q};
use crate::r3_tbl2_ffi::{cstr_str, pg_alloc_in, tbl_pg_val, tbl_pg_void};

const SIFT_PAGEMASK_WORDS: usize = 4;
const SIFT_TBL_VER_ALL: c_int = 0;
const SCV_I32: c_int = 0;
const SCV_I64: c_int = 1;
const SCV_CODE: c_int = 3;
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;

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
    let t = unsafe { &*arg.cast::<SiftF1TblRs>() };
    let tomb_ptr = unsafe { ptr_at(t.st, rel_off::TOMB) };
    let lo_key = u64::from(sb) * (u64::from(SIFT_SB_PAGES) << 16);
    let hi_key = u64::from(sb + 1) * (u64::from(SIFT_SB_PAGES) << 16) - 1;
    let pl = (sb < t.wbuf_lo || sb > t.wbuf_hi)
        && !unsafe { sift_tomb_any(tomb_ptr.cast(), lo_key, hi_key) }
        && unsafe { sift_tbl_vers_sb(t.rel, t.snapshot, t.vers, sb) } == SIFT_TBL_VER_ALL;
    unsafe {
        ptr::write_bytes(pm, if pl { 0xFF } else { 0 }, SIFT_PAGEMASK_WORDS);
    }
}

pub(crate) unsafe extern "C" fn rdr_vis_pg_cb(arg: *mut c_void, blk: u32, om: *mut u64) -> c_int {
    let t = unsafe { &*arg.cast::<SiftF1TblRs>() };
    unsafe { tbl_pg_val(t.rel, || filter_page_vers_rs(t.rel, &t.ss, blk, om, false)) }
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
    vec: *mut c_void,
) -> Result<(), SiftError> {
    let leaves: *const u8 = unsafe { rd_at(t.lay, src_off::LAYOUT_LEAF) };
    let lf = unsafe { leaves.add(leaf * src_off::LEAF_SIZE).cast::<c_void>() };
    let attno: c_int = unsafe { rd_at(lf, src_off::LEAF_ATTNO) };
    let desc = f1_tup(19, &[t.rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let att_info = f1_tup(13, &[desc], &[], i64::from(attno), 0)?;
    let attname: *const c_char = att_info.p[0].cast();
    let b_ptr = t.buf[leaf].as_mut_ptr().cast::<c_void>();
    let _ = f1_stor_b(31, &[t.cxt, b_ptr], &[n as u64], 0)?;
    if t.wcxt[leaf].is_null() {
        t.wcxt[leaf] = mcxt_create_default(t.cxt)?;
    }
    mcxt_reset(t.wcxt[leaf])?;
    let wd = WideDictGuard(sift_rs_f1_wide_dict_new(MAX_ALLOC_SIZE));
    let b_data: *mut u32 = unsafe { rd_at(b_ptr, src_off::LBUF_DATA) };
    let b_isnull: *mut bool = unsafe { rd_at(b_ptr, src_off::LBUF_ISNULL) };
    let mut has_null = false;
    let old = unsafe { MemoryContextSwitchTo(t.wcxt[leaf]) };
    let res: Result<(u32, *mut u32, *mut u8), SiftError> = (|| {
        let v_nulls: *const u64 = v.map_or(ptr::null(), |vr| unsafe {
            rd_at((vr as *const CSiftColVecRaw).cast(), col_off::VEC_NULLS)
        });
        let def_p: *const c_void = p.map_or(ptr::null(), |pr| unsafe {
            let cols: *const u8 = rd_at(pr.schema, col_off::SCHEMA_COLS);
            cols.add((pr.col[leaf] as usize) * col_off::DEF_SIZE).cast()
        });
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
                crate::f1_tbl_dml_ffi::f1_datum_io::value_out_rs(
                    desc,
                    attno,
                    def_p,
                    (vr as *const CSiftColVecRaw).cast(),
                    i as u32,
                )?
            } else {
                dflt
            };
            let det = f1_tup(15, &[desc], &[d], i64::from(attno), 0)?;
            let img = det.u[0] as usize as *const u8;
            let len = det.u[1] as u32;
            let mut code = 0u32;
            host_try(|eb| unsafe {
                sift_rs_f1_wide_dict_intern(wd.0, img, len, attname, &mut code, eb)
            })?;
            unsafe { *b_data.add(i) = code };
        }
        let mut nd = 0u32;
        let mut roff: *const u32 = ptr::null();
        let mut rbytes: *const u8 = ptr::null();
        let mut nbytes = 0usize;
        unsafe { sift_rs_f1_wide_dict_view(wd.0, &mut nd, &mut roff, &mut rbytes, &mut nbytes) };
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
        ptr::write_bytes(vec.cast::<u8>(), 0, 48);
        wr_at::<*mut c_void>(vec, src_off::VEC_DATA, b_data.cast());
        wr_at::<*mut bool>(
            vec,
            src_off::VEC_ISNULL,
            if has_null { b_isnull } else { ptr::null_mut() },
        );
        wr_at::<*mut c_void>(vec, src_off::VEC_DICT, dp);
        wr_at::<usize>(vec, src_off::VEC_N, n);
    }
    Ok(())
}

fn prep_src_buf(cxt: *mut c_void, b_ptr: *mut c_void, n: u64) -> Result<CSiftSrcBuf, SiftError> {
    let _ = f1_stor_b(31, &[cxt, b_ptr], &[n], 0)?;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_tbl_read(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    vec: *mut c_void,
) {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    let lf_i = leaf as usize;
    unsafe {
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
                    let _ = f1_stor_b(31, &[t.cxt, b_ptr], &[n as u64], 0)?;
                    let b_data: *mut u8 = rd_at(b_ptr, src_off::LBUF_DATA);
                    let b_isn: *mut u8 = rd_at(b_ptr, src_off::LBUF_ISNULL);
                    let b_ovf: *mut u64 = rd_at(b_ptr, src_off::LBUF_OVF);
                    ptr::write_bytes(b_data, 0, (n + SIFT_SRC_PAD) * esz);
                    ptr::write_bytes(b_isn, 1, n);
                    ptr::write_bytes(b_ovf, 0xFF, nw);
                    if (n & 63) != 0 && nw > 0 {
                        *b_ovf.add(nw - 1) = (1u64 << (n & 63)) - 1;
                    }
                    ptr::write_bytes(vec.cast::<u8>(), 0, 48);
                    wr_at(vec, src_off::VEC_DATA, b_data);
                    wr_at(vec, src_off::VEC_ISNULL, b_isn);
                    wr_at(vec, src_off::VEC_OVF, b_ovf);
                    wr_at::<usize>(vec, src_off::VEC_N, n);
                    if vtype == SCV_CODE {
                        let ad = t.adict[lf_i].as_mut_ptr().cast::<c_void>();
                        if rd_at::<*const c_void>(ad, src_off::DICT_ID).is_null() {
                            let off = pg_alloc_in(t.cxt.cast(), 2 * size_of::<u32>(), true)?
                                .cast::<u32>();
                            ptr::write_bytes(off, 0, 2);
                            let bytes = pg_alloc_in(t.cxt.cast(), 1, false)?.cast::<u8>();
                            wr_at(ad, src_off::DICT_ID, ad);
                            wr_at::<u32>(ad, src_off::DICT_N, 0);
                            wr_at(ad, src_off::DICT_OFF, off);
                            wr_at(ad, src_off::DICT_BYTES, bytes);
                        }
                        wr_at(vec, src_off::VEC_DICT, ad);
                    }
                    return Ok(());
                }
                let attno: c_int = rd_at(lf, src_off::LEAF_ATTNO);
                let desc = f1_tup(19, &[t.rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
                let ma = f1_tup(10, &[desc], &[], i64::from(attno), 0)?;
                let d = ma.u[0];
                let isn = ma.u[1] != 0;
                if rd_at::<bool>(lf, src_off::LEAF_WIDE) {
                    return rdr_wide_read_rs(t, lf_i, None, None, n, d, isn, vec);
                }
                let _ = f1_stor_b(31, &[t.cxt, b_ptr], &[n as u64], 0)?;
                let b_data: *mut u8 = rd_at(b_ptr, src_off::LBUF_DATA);
                let b_isn: *mut u8 = rd_at(b_ptr, src_off::LBUF_ISNULL);
                ptr::write_bytes(b_data, 0, (n + SIFT_SRC_PAD) * esz);
                ptr::write_bytes(vec.cast::<u8>(), 0, 48);
                wr_at(vec, src_off::VEC_DATA, b_data);
                wr_at::<usize>(vec, src_off::VEC_N, n);
                if isn {
                    ptr::write_bytes(b_isn, 1, n);
                    wr_at(vec, src_off::VEC_ISNULL, b_isn);
                } else {
                    let abs_v: i64 = rd_at(t.absent[lf_i].as_ptr().cast(), src_off::CONST_V);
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
                        let off =
                            pg_alloc_in(t.cxt.cast(), 2 * size_of::<u32>(), true)?.cast::<u32>();
                        ptr::write_bytes(off, 0, 2);
                        let (len, src_p) = if isn {
                            (0usize, ptr::null())
                        } else {
                            let td = f1_tup(48, &[], &[d], 0, 3)?;
                            (td.u[1] as usize, td.u[0] as usize as *const u8)
                        };
                        let bytes = pg_alloc_in(t.cxt.cast(), len + 1, false)?.cast::<u8>();
                        if len > 0 {
                            *off.add(1) = len as u32;
                            ptr::copy_nonoverlapping(src_p, bytes, len);
                        }
                        wr_at(ad, src_off::DICT_ID, ad);
                        wr_at::<u32>(ad, src_off::DICT_N, u32::from(!isn));
                        wr_at(ad, src_off::DICT_OFF, off);
                        wr_at(ad, src_off::DICT_BYTES, bytes);
                    }
                    wr_at(vec, src_off::VEC_DICT, ad);
                }
                return Ok(());
            }

            unsafe fn srcsel_read_col(
                sel: &mut [u8],
                unit: *mut c_void,
                col: c_int,
            ) -> Result<CSiftColVecRaw, SiftError> {
                let mut v = CSiftColVecRaw::default();
                let _ = unsafe {
                    f1_stor_b(
                        35,
                        &[sel.as_mut_ptr().cast(), unit, (&raw mut v).cast()],
                        &[],
                        i64::from(col),
                    )?
                };
                Ok(v)
            }

            let nm = cstr_str(lf.cast::<u8>().add(src_off::LEAF_NAME).cast());
            let b_ptr = t.buf[lf_i].as_mut_ptr().cast::<c_void>();
            if nm == "#present" {
                let v = srcsel_read_col(&mut t.sel, (&raw mut p.unit).cast(), col)?;
                let vn = v.n as usize;
                let _ = f1_stor_b(31, &[t.cxt, b_ptr], &[vn as u64], 0)?;
                let b_data: *mut i64 = rd_at(b_ptr, src_off::LBUF_DATA);
                let b_isn: *mut bool = rd_at(b_ptr, src_off::LBUF_ISNULL);
                let v_nulls: *const u64 = rd_at((&raw const v).cast(), col_off::VEC_NULLS);
                for i in 0..vn {
                    let isnull = !v_nulls.is_null() && sift_col_bit_test(v_nulls, i as u32);
                    *b_isn.add(i) = isnull;
                    *b_data.add(i) = i64::from(!isnull);
                }
                ptr::write_bytes(b_data.add(vn), 0, SIFT_SRC_PAD);
                ptr::write_bytes(vec.cast::<u8>(), 0, 48);
                wr_at(vec, src_off::VEC_DATA, b_data);
                wr_at(
                    vec,
                    src_off::VEC_ISNULL,
                    if !v_nulls.is_null() {
                        b_isn
                    } else {
                        ptr::null_mut()
                    },
                );
                wr_at::<usize>(vec, src_off::VEC_N, vn);
                return Ok(());
            }

            let wide: bool = rd_at(lf, src_off::LEAF_WIDE);
            let compact: bool = rd_at(t.sel.as_ptr().cast(), src_off::SEL_COMPACT);
            if !wide && !compact {
                let lane_n = f1_stor_b(73, &[(&raw mut p.unit).cast()], &[], i64::from(col))?.u[0];
                let mut sbuf = prep_src_buf(t.cxt, b_ptr, lane_n)?;
                let _ = f1_stor_b(
                    70,
                    &[
                        t.sel.as_mut_ptr().cast(),
                        (&raw mut p.unit).cast(),
                        lf.cast_mut(),
                        (&raw mut sbuf).cast(),
                        t.dict[lf_i].as_mut_ptr().cast(),
                        vec,
                    ],
                    &[],
                    i64::from(col),
                )?;
                return Ok(());
            }

            let mut v = srcsel_read_col(&mut t.sel, (&raw mut p.unit).cast(), col)?;
            let v_dict: *const c_void = rd_at((&raw const v).cast(), col_off::VEC_DICT);
            if wide && !(t.raw[lf_i] && !v_dict.is_null()) {
                return rdr_wide_read_rs(t, lf_i, Some(p), Some(&v), v.n as usize, 0, false, vec);
            }
            let mut sbuf = prep_src_buf(t.cxt, b_ptr, u64::from(v.n))?;
            let _ = f1_stor_b(
                71,
                &[
                    t.sel.as_mut_ptr().cast(),
                    lf.cast_mut(),
                    (&raw mut v).cast(),
                    (&raw mut sbuf).cast(),
                    t.dict[lf_i].as_mut_ptr().cast(),
                    vec,
                ],
                &[],
                0,
            )?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_filter_types(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
) -> bool {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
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
                *known = f1_stor_b(
                    34,
                    &[
                        t.sel.as_mut_ptr().cast(),
                        p.src,
                        (&raw mut p.unit).cast(),
                        bits.cast(),
                    ],
                    &[u64::from(typid), u64::from(astext), u64::from(types)],
                    i64::from(col),
                )?
                .u[0]
                    != 0;
            }
            let nrow: u32 = rd_at(unit, src_off::UNIT_NROW);
            Ok(sift_srcsel_rows_left(bits, nrow))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_rows(
    impl_ptr: *mut c_void,
    unit: *const c_void,
) -> c_int {
    let t = unsafe { &*impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        if rd_at::<bool>(t.sel.as_ptr().cast(), src_off::SEL_COMPACT) {
            return -1;
        }
        tbl_pg_val(ptr::null_mut(), || {
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            Ok(f1_stor_b(75, &[(&raw mut p.unit).cast()], &[], 0)?.u[0] as c_int)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_head(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    desc: bool,
    want: u32,
    out: *mut c_void,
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
            Ok(f1_stor_b(
                36,
                &[(&raw mut p.unit).cast(), out],
                &[u64::from(desc), u64::from(want)],
                i64::from(col),
            )?
            .u[0]
                != 0)
        })
    }
}

#[unsafe(no_mangle)]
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
            let cols: *const u8 = rd_at(p.schema, col_off::SCHEMA_COLS);
            let def = cols.add((col as usize) * col_off::DEF_SIZE);
            Ok(f1_stor_b(
                37,
                &[(&raw mut p.unit).cast(), def.cast_mut().cast(), agg],
                &[],
                i64::from(col),
            )?
            .u[0]
                != 0)
        })
    }
}

fn ensure_hcx(t: &mut SiftF1TblRs) -> Result<*mut c_void, SiftError> {
    if t.hcx.is_null() {
        t.hcx = f1_xact(23, &[t.cxt], &[], 0)?.u[0] as usize as *mut c_void;
    }
    mcxt_reset(t.hcx)?;
    Ok(t.hcx)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_hist(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    dim: c_int,
    need: *const c_void,
    h: *mut c_void,
) -> bool {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let lf = dim % (SIFT_SRC_CAL as c_int);
            let Some((p, col)) = unit_part_col(unit, lf) else {
                return Ok(false);
            };
            let cols: *const u8 = rd_at(p.schema, col_off::SCHEMA_COLS);
            let def = cols.add((col as usize) * col_off::DEF_SIZE);
            Ok(f1_stor_b(
                38,
                &[
                    (&raw mut p.unit).cast(),
                    def.cast_mut().cast(),
                    hcx,
                    p.col.as_mut_ptr().cast(),
                    p.leaf_of_col.as_mut_ptr().cast(),
                    need.cast_mut(),
                    t.hdict.as_mut_ptr().cast(),
                    h,
                ],
                &[],
                i64::from(dim - lf + col),
            )?
            .u[0]
                != 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_rollup(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    list: c_int,
    need: *const c_void,
    r: *mut c_void,
) -> bool {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let p = &mut *rd_at::<*mut TblPartRs>(unit, src_off::UNIT_PRIV);
            let col = if list < 0 { -1 } else { p.col[list as usize] };
            if list >= 0 && col < 0 {
                return Ok(false);
            }
            Ok(f1_stor_b(
                39,
                &[
                    (&raw mut p.unit).cast(),
                    hcx,
                    p.col.as_mut_ptr().cast(),
                    p.leaf_of_col.as_mut_ptr().cast(),
                    need.cast_mut(),
                    t.rdict.as_mut_ptr().cast(),
                    r,
                ],
                &[],
                i64::from(col),
            )?
            .u[0]
                != 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_presence(
    impl_ptr: *mut c_void,
    unit: *const c_void,
    leaf: c_int,
    pr: *mut c_void,
) -> bool {
    let t = unsafe { &mut *impl_ptr.cast::<SiftF1TblRs>() };
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let hcx = ensure_hcx(t)?;
            let Some((p, col)) = unit_part_col(unit, leaf) else {
                return Ok(false);
            };
            Ok(f1_stor_b(
                40,
                &[(&raw mut p.unit).cast(), hcx, pr],
                &[],
                i64::from(col),
            )?
            .u[0]
                != 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_rdr_unit_seg(
    _impl_ptr: *mut c_void,
    unit: *const c_void,
) -> *const c_void {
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

#[unsafe(no_mangle)]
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
            Ok(f1_stor_b(
                41,
                &[
                    (&raw mut p.unit).cast(),
                    p.leaf_of_col.as_mut_ptr().cast(),
                    h,
                ],
                &[],
                i64::from(col),
            )?
            .u[0]
                != 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_tbl_preagg(rel: *mut c_void, pa: *mut c_void) {
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel_impl(rel)?;
            let l = layout_of_rs(rel, st)?;
            let schema = (*l).schema;
            let mut sp = vec![0u8; 3512];
            pagg_spec_rs(rel, schema, sp.as_mut_ptr().cast())?;
            sift_ktab_spec(schema.cast(), sp.as_mut_ptr().cast());
            sift_src_preagg_spec(sp.as_ptr().cast(), pa.cast());
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_tbl_stats(rel: *mut c_void, out_st: *mut c_void) {
    unsafe {
        tbl_pg_void(rel, || {
            let tr = tbl_rel_impl(rel)?;
            refresh_rs(rel, tr)?;
            let l = layout_of_rs(rel, tr)?;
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
            let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0);
            let tab = f1_xact(45, &[rel], &[relid], 0)?;
            let dead = f64::from_bits(tab.u[1]);
            let nrows = f64::from_bits(tab.u[2]).max(0.0);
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
                nwbuf as c_int,
                dead,
                nunits,
                u64::from(SIFT_SB_PAGES),
            );
            refresh_rs(rel, tr)?;
            let nwbuf2 = rd_at::<c_int>(tr, rel_off::NWBUF).max(0) as usize;
            let wbuf2: *mut CSiftTblSeg = rd_at(tr, rel_off::WBUF);
            let mut pages = 0.0f64;
            for i in 0..nwbuf2 {
                let seg = wbuf2.add(i);
                (*seg).npages = 0;
                let _ = wbuf_page_rs(rel, seg, 0)?;
                pages += f64::from((*seg).npages);
            }
            let nblks = f1_buf(5, &[rel], &[], 0)?.u[0].max(1) as f64;
            wr_at::<f64>(out_st, src_off::STATS_EXACT_FRAC, exact_frac);
            wr_at::<f64>(out_st, src_off::STATS_ROW_FRAC, (pages / nblks).min(1.0));
            let mut ls_buf = vec![0u8; SIFT_COL_MAX_COLS * col_off::LEAF_STATS_SIZE];
            let mut wovf = [false; SIFT_COL_MAX_COLS];
            let mut wjnull = [false; SIFT_COL_MAX_COLS];
            path_stats_rs(
                rel,
                tr,
                ls_buf.as_mut_ptr().cast(),
                wovf.as_mut_ptr(),
                wjnull.as_mut_ptr(),
            )?;
            let ncols = rd_at::<c_int>(cur, col_off::SCHEMA_NCOLS);
            let nleaves = (ncols - 1).max(0) as usize;
            let cols: *mut c_void = rd_at(cur, col_off::SCHEMA_COLS);
            let _ = f1_stor_b(
                65,
                &[
                    cols,
                    ls_buf.as_mut_ptr().cast(),
                    wovf.as_mut_ptr().cast(),
                    wjnull.as_mut_ptr().cast(),
                    out_st,
                ],
                &[],
                nleaves as i64,
            )?;
            let nd_base = out_st
                .cast::<u8>()
                .add(src_off::STATS_NDISTINCT)
                .cast::<f64>();
            for i in 0..nleaves.min(128) {
                let def = cols.cast::<u8>().add(i * col_off::DEF_SIZE);
                let attno: i16 = rd_at(def.cast(), col_off::DEF_ATTNO);
                let path: *const c_char = rd_at(def.cast(), col_off::DEF_PATH);
                if attno > 0 && !path.is_null() && *path != 0 {
                    continue;
                }
                let st_a = f1_tup(49, &[], &[relid], i64::from(attno), 0)?;
                if st_a.u[0] != 0 {
                    let mut nd = f64::from_bits(st_a.u[1]);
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
