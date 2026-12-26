//! Live C-ABI cutover replacing `src/col/granule/part/write.c`.

pub(crate) mod schema;
pub(crate) use self::schema::{part_add_tstride_section_impl, part_encode_schema_impl};
pub use self::schema::{
    sift_exc_classify_col, sift_granule_xid_bounds, sift_part_add_section,
    sift_part_compressible_bytes, sift_r3_granule_summarize, sift_r3_part_add_tstride_section,
    sift_r3_part_encode_schema, sift_r3_part_put_str_dict, sift_r3_part_write_rows,
    sift_r3_row_elems_fit, sift_r3_rows_granule_len,
};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CColIn, CGranuleDesc, CPartBuf, CPartDesc};
use crate::f2d_storage_ffi::granule_abi::{CGranuleIn, CStringInfoData};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::*;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_stream::{
    part_rows_writer_append_impl, part_rows_writer_finish_impl, part_rows_writer_open_impl,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::{
    CDictsEntry, CPartDicts, CRowVer, CTStrideHeader, CTimeStride,
};
use crate::r3_f2_gp_ffi::{err_from_buf, invalid_err, limit_err, scope_alloc, scope_free};

fn zone_add_float(z: &mut CZone, v: f64) {
    if (z.flags & SIFT_ZONE_FLOAT) == 0 {
        z.flags |= SIFT_ZONE_FLOAT | SIFT_ZONE_ALL_INT_EXACT;
    }
    if !f8_exact_int(v) {
        z.flags &= !SIFT_ZONE_ALL_INT_EXACT;
    }
    if v.is_nan() {
        z.flags |= SIFT_ZONE_HAS_NAN;
    } else if (z.flags & SIFT_ZONE_NONE) != 0 {
        let nv = if v == 0.0 { 0.0 } else { v };
        z.set_f64(nv, nv);
        z.flags &= !SIFT_ZONE_NONE;
    } else {
        let nv = if v == 0.0 { 0.0 } else { v };
        let lo = if z.fmin() < nv { z.fmin() } else { nv };
        let hi = if z.fmax() > nv { z.fmax() } else { nv };
        z.set_f64(lo, hi);
    }
}

fn zone_of_values(z: &mut CZone, col: &CColIn, nv: c_int) {
    let is_float = col.kind == (SIFT_CELL_F8 as i32);
    z.flags = SIFT_ZONE_NONE;
    z.nnull = 0;
    for r in 0..nv as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !col.isnull.is_null() && unsafe { *col.isnull.add(r) } {
            z.nnull += 1;
        } else if is_float {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            zone_add_float(z, unsafe { *col.f.add(r) });
        } else if col.kind != (SIFT_CELL_INT as i32) {
            continue;
        } else if (z.flags & SIFT_ZONE_NONE) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let v = unsafe { *col.i.add(r) };
            z.set_i64(v, v);
            z.flags &= !SIFT_ZONE_NONE;
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let v = unsafe { *col.i.add(r) };
            z.set_i64(z.min_i64().min(v), z.max_i64().max(v));
        }
    }
}

fn part_put_strides(out: *mut CPartBuf, time: &CColIn, cnt: c_int) -> Result<(), SiftError> {
    let mut from = 0;
    while from < cnt {
        let mut st = CTimeStride {
            time_min: i64::MAX,
            time_max: i64::MIN,
        };
        let end = (from + SIFT_TSTRIDE_ROWS).min(cnt);
        for r in from as usize..end as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if time.isnull.is_null() || !unsafe { *time.isnull.add(r) } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let v = unsafe { *time.i.add(r) };
                st.time_min = st.time_min.min(v);
                st.time_max = st.time_max.max(v);
            }
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_buf_append_try(
                out,
                (&raw const st).cast(),
                core::mem::size_of::<CTimeStride>() as u64,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        from += SIFT_TSTRIDE_ROWS;
    }
    Ok(())
}

#[inline]
fn value_string_bytes(col: &CColIn, v: u32) -> u64 {
    let sl = if !col.slen.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *col.slen.add(v as usize) as u64 }
    } else {
        0
    };
    let xplen = col_xplen(col);
    let xl = if !xplen.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *xplen.add(v as usize) as u64 }
    } else {
        0
    };
    sl + xl
}

fn row_string_bytes(rows: *const c_void, r: c_int) -> u64 {
    let nc = rows_ncols(rows) as usize;
    let cols = rows_cols(rows);
    let mut bytes = 0u64;
    for c in 0..nc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { &*cols.add(c) };
        if !col.eoff.is_null() {
            continue;
        }
        if col.group1 > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let eoff = unsafe { (*cols.add(col.group1 as usize - 1)).eoff };
            if !eoff.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let e0 = unsafe { *eoff.add(r as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let e1 = unsafe { *eoff.add(r as usize + 1) };
                for e in e0..e1 {
                    bytes += value_string_bytes(col, e);
                }
                continue;
            }
        }
        bytes += value_string_bytes(col, r as u32);
    }
    bytes
}

#[inline]
fn slice_len(gcols: *const CColIn, c: usize, cnt: c_int) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let col = unsafe { &*gcols.add(c) };
    if col.group1 > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let eoff = unsafe { (*gcols.add(col.group1 as usize - 1)).eoff };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        (unsafe { *eoff.add(cnt as usize) - *eoff }) as c_int
    } else {
        cnt
    }
}

#[inline]
fn column_values(rows: *const c_void, c: usize) -> c_int {
    let cols = rows_cols(rows);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let col = unsafe { &*cols.add(c) };
    if col.group1 > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let eoff = unsafe { (*cols.add(col.group1 as usize - 1)).eoff };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *eoff.add(rows_nrows(rows) as usize) as c_int }
    } else {
        rows_nrows(rows)
    }
}

pub(crate) fn row_elems_fit_impl(n: u64) -> Result<(), SiftError> {
    if n > (SIFT_GRANULE_ROWS as u64) {
        return Err(limit_err(
            format!(
                "sift: a row has more than {SIFT_GRANULE_ROWS} elements in one array of objects"
            ),
            "Take the array out of the paths of the index.",
        ));
    }
    Ok(())
}

pub(crate) fn rows_granule_len_impl(rows: *const c_void, from: c_int) -> Result<c_int, SiftError> {
    let mut to = from;
    let mut cap = rows_nrows(rows);
    let mut bytes = 0u64;
    let gends = rows_granule_ends(rows);
    if !gends.is_null() {
        let ngends = rows_ngranule_ends(rows) as usize;
        for i in 0..ngends {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ge = unsafe { *gends.add(i) };
            if ge > from as u32 {
                cap = cap.min(ge as c_int);
                break;
            }
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let max_rows = unsafe { sift_r3_gpw_f2_granule_rows() };
    // SAFETY: reads `granule_bytes_max` limit via `sift_host_limit_get`.
    let max_bytes = unsafe {
        crate::c_host::sift_host_limit_get(
            c"granule_bytes_max".as_ptr(),
            (crate::r3_f2_gp_ffi::MAX_ALLOC_SIZE / 4) as i64,
        )
    } as u64;
    let nc = rows_ncols(rows) as usize;
    let cols = rows_cols(rows);
    while to < cap && to - from < max_rows {
        let mut fits = true;
        for c in 0..nc {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let eoff = unsafe { (*cols.add(c)).eoff };
            if !eoff.is_null()
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && (unsafe { *eoff.add(to as usize + 1) - *eoff.add(from as usize) } as u64)
                    > (SIFT_GRANULE_ROWS as u64)
            {
                fits = false;
                break;
            }
        }
        bytes += row_string_bytes(rows, to);
        if !fits || (to > from && bytes > max_bytes) {
            break;
        }
        to += 1;
    }
    if to == from {
        row_elems_fit_impl((SIFT_GRANULE_ROWS as u64) + 1)?;
    }
    Ok(to - from)
}

fn adopted_str_dict(adopt: *const CPartDicts, col: c_int) -> *const c_void {
    if adopt.is_null() {
        return ptr::null();
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let n = unsafe { (*adopt).n } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let d = unsafe { (*adopt).d };
    for i in 0..n {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pd = unsafe { &*d.add(i) };
        if pd.col as c_int == col && pd.kind == SIFT_DICT_KIND_STR && pd.n > 0 {
            return core::ptr::from_ref(pd).cast();
        }
    }
    ptr::null()
}

fn part_dict_encs(rows: *const c_void) -> Result<*mut *mut c_void, SiftError> {
    let nc = rows_ncols(rows);
    let dicts = scope_alloc(
        (nc.max(1) as usize) * core::mem::size_of::<*mut c_void>(),
        true,
    )?
    .cast::<*mut c_void>();
    let mut nd = 0usize;
    let cols = rows_cols(rows);
    let adopt_flag = rows_adopt_str_dicts(rows);
    let adopt = rows_adopt_dicts(rows);
    for c in 0..nc as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut d: *mut c_void = unsafe { (*cols.add(c)).pdict.cast_mut().cast() };
        if d.is_null() && adopt_flag {
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_gpw_dict_enc_adopt_try(
                        cols.add(c),
                        column_values(rows, c),
                        adopted_str_dict(adopt, c as c_int),
                        &mut d,
                        eb,
                    )
                }
            })?;
        }
        if d.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_gpw_dict_enc_build_try(cols.add(c), column_values(rows, c), &mut d, eb)
                }
            })?;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *dicts.add(c) = d };
        if !d.is_null() {
            nd += 1;
        }
    }
    if nd == 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dicts.cast()) };
        return Ok(ptr::null_mut());
    }
    Ok(dicts)
}

pub(crate) fn part_put_str_dict_impl(
    sec: *mut CPartBuf,
    c: c_int,
    d: *const c_void,
    pol: *const CCcPolicy,
) -> Result<CDictsEntry, SiftError> {
    let dn = dict_enc_n(d);
    let nchunks = dn.div_ceil(SIFT_DICTS_CHUNK);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let off = unsafe { (*sec).len };
    let mut ent = CDictsEntry {
        col: c as u16,
        nchunks: dict_pack_nc(SIFT_DICT_KIND_STR, nchunks),
        n: dn,
        off,
        len: 0,
    };
    let mut from = 0u32;
    while from < dn {
        let cnt = SIFT_DICTS_CHUNK.min(dn - from);
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_gpw_put_str_dict_chunk_try(sec, d, from, cnt, pol, eb) }
        })?;
        from += SIFT_DICTS_CHUNK;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    ent.len = unsafe { (*sec).len } - ent.off;
    Ok(ent)
}

fn put_dicts(
    rows: *const c_void,
    tier: c_int,
    dicts: *mut *mut c_void,
    pc: *const CPartCodecs,
    sec: *mut CPartBuf,
) -> Result<(), SiftError> {
    let nc = rows_ncols(rows) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut nd = unsafe { (*pc).nentries } as usize;
    for c in 0..nc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !dicts.is_null() && !unsafe { *dicts.add(c) }.is_null() {
            nd += 1;
        }
    }
    let mut pol = CCcPolicy::default();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe {
        sift_cc_policy_tier(
            (&raw mut pol).cast(),
            tier,
            rows_compress_alg(rows) as c_int,
        )
    };
    let ent =
        scope_alloc(nd.max(1) * core::mem::size_of::<CDictsEntry>(), true)?.cast::<CDictsEntry>();
    let hdr = [nd as u32, 0u32];
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_r3_gpw_buf_append_try(sec, hdr.as_ptr().cast(), 8, &mut eb) };
    if st != SiftStatus::Ok {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(ent.cast()) };
        return Err(err_from_buf(st, &eb));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st = unsafe {
        sift_r3_gpw_buf_zero_try(
            sec,
            (nd * core::mem::size_of::<CDictsEntry>()) as u64,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(ent.cast()) };
        return Err(err_from_buf(st, &eb));
    }
    let mut k = 0usize;
    for c in 0..nc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !dicts.is_null() && !unsafe { *dicts.add(c) }.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let e = part_put_str_dict_impl(sec, c as c_int, unsafe { *dicts.add(c) }, &pol)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *ent.add(k) = e };
            k += 1;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        } else if !unsafe { *(*pc).raw.add(c) }.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let is_zstd = !unsafe { *(*pc).cdict.add(c) }.is_null();
            let kind = if is_zstd {
                SIFT_DICT_KIND_ZSTD
            } else {
                SIFT_DICT_KIND_FSST
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rawlen = unsafe { *(*pc).rawlen.add(c) };
            let n = if is_zstd {
                rawlen
            } else {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_gpw_fsst_nsym(*(*pc).fsst.add(c)) }
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *ent.add(k) = CDictsEntry {
                    col: c as u16,
                    nchunks: dict_pack_nc(kind, 0),
                    n,
                    off: (*sec).len,
                    len: rawlen as u64,
                };
            }
            k += 1;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_gpw_buf_append_try(sec, (*(*pc).raw.add(c)).cast(), rawlen as u64, &mut eb)
            };
            if st != SiftStatus::Ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(ent.cast()) };
                return Err(err_from_buf(st, &eb));
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st = unsafe { sift_r3_gpw_buf_pad8_try(sec, &mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(ent.cast()) };
                return Err(err_from_buf(st, &eb));
            }
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            ent.cast::<u8>(),
            (*sec).data.add(8).cast::<u8>(),
            nd * core::mem::size_of::<CDictsEntry>(),
        );
        scope_free(ent.cast());
    }
    Ok(())
}

fn single_xact(xmin: *const u32, cmin: *const u32, cnt: c_int) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let x0 = unsafe { *xmin };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let c0 = unsafe { *cmin };
    for r in 0..cnt as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let xr = unsafe { *xmin.add(r) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !xid_is_normal(xr) || xr != x0 || unsafe { *cmin.add(r) } != c0 {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn granule_summarize_impl(
    g: u32,
    cnt: c_int,
    nc: c_int,
    gi: *const CGranuleIn,
    gcols: *const CColIn,
    rec: *const c_char,
    gd: *mut CGranuleDesc,
    tix: *mut CTidIndexEntry,
    tid_end: *mut u32,
    zones_out: *mut CZone,
    zone_stride: usize,
    range_types: *const u32,
    time_col: c_int,
    tstride_off: *mut u32,
    xmin: *const u32,
    cmin: *const u32,
    dicts: *const *const c_void,
    st: *mut CGranuleSummaryState,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let gi_ref = unsafe { &*gi };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st_ref = unsafe { &mut *st };
    if st_ref.pmin == 0 || gi_ref.min_xid < st_ref.pmin {
        st_ref.pmin = gi_ref.min_xid;
    }
    if st_ref.pmax == 0 || gi_ref.max_xid > st_ref.pmax {
        st_ref.pmax = gi_ref.max_xid;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*tix).tid_min = gd_tid_min(gd);
        (*tix).tid_max = gd_tid_max(gd);
        (*tix).blk_bloom = 0;
        *tid_end = sift_r3_gpw_granule_tid_end(rec);
        for r in 0..cnt as usize {
            (*tix).blk_bloom |= tid_block_bit(*gi_ref.tid.add(r));
        }
    }
    let mut eb = SiftErrBuf::zeroed();
    for c in 0..nc as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let z = unsafe { &mut *zones_out.add(c * zone_stride) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { &*gcols.add(c) };
        let nv = slice_len(gcols, c, cnt);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cref_ptr = unsafe { rec.cast::<u8>().add(16 + (c + 1) * 16) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let enc = unsafe { *cref_ptr.add(8).cast::<u16>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cref_len = unsafe { *cref_ptr.add(4).cast::<u32>() };

        zone_of_values(z, col, nv);
        let promo = col_promo(col);
        if !promo.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let pkind = unsafe { (*promo).kind };
            if pkind != SIFT_PROMO_PREFIX_INT && (enc & SIFT_ENC_MASK) == SIFT_CENC_STR_PROMO {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe {
                    sift_r3_gpw_promo_zone_try(
                        promo,
                        col,
                        cnt,
                        core::ptr::from_mut(z).cast(),
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
        }
        if (enc & SIFT_ENC_KEY_ALL_ABSENT) != 0 {
            z.flags |= SIFT_ZONE_KEY_ALL_ABSENT;
        }
        if (enc & SIFT_ENC_KEY_ALL_PRESENT) != 0 {
            z.flags |= SIFT_ZONE_KEY_ALL_PRESENT;
        }
        if col_key_leaf(col) && (enc & SIFT_ENC_KEY_ANY) != 0 {
            let mut key_exact = true;
            if !col.tag.is_null() {
                for r in 0..nv as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if unsafe { *col.tag.add(r) } == SIFT_COLTAG_UNSURE {
                        key_exact = false;
                        break;
                    }
                }
            }
            if key_exact {
                z.flags |= SIFT_ZONE_KEY_EXACT;
            }
        }
        if !st_ref.col_stats.is_null() {
            let d = if !dicts.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *dicts.add(c) }
            } else {
                ptr::null()
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_col_stats_granule_try(
                    st_ref.col_stats,
                    c as c_int,
                    col,
                    nv,
                    z.nnull,
                    cref_ptr.cast(),
                    d,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        if col.kind != (SIFT_CELL_STR as i32) || col.hint != SIFT_CHINT_UUID {
            st_ref.comp_bytes += cref_len as u64;
        }
    }
    if !st_ref.mstats.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_gpw_mstats_granule_try(st_ref.mstats, gcols, nc, cnt, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    if !st_ref.agg_totals.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_agg_totals_add_try(st_ref.agg_totals, g, cnt, nc, gcols, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    if !range_types.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_range_zone_build_try(
                st_ref.range_zones,
                g,
                cnt,
                gcols,
                nc,
                range_types,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *tstride_off = ((*st_ref.tstride).len / core::mem::size_of::<CTimeStride>() as u64) as u32;
    }
    if time_col > 0 {
        part_put_strides(
            st_ref.tstride,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*gcols.add(time_col as usize - 1) },
            cnt,
        )?;
    }
    for c in 0..nc as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { &*gcols.add(c) };
        if !col.tag.is_null() {
            let mut n_entries = 0u32;
            let nv = slice_len(gcols, c, cnt);
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let cf = unsafe { sift_exc_classify_col(col, nv, &mut n_entries) };
            if n_entries > 0 {
                let es = CVariantExcSummary {
                    granule: g,
                    col: c as u16,
                    class_flags: cf,
                    n_entries,
                    _pad: 0,
                };
                append_pod_buf(st_ref.excs, &es)?;
            }
        }
    }
    if !gi_ref.all_frozen {
        st_ref.unfrozen = true;
        if single_xact(xmin, cmin, cnt) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *gd_flags_mut(gd) |= SIFT_GDESC_SINGLE_XACT;
                *gd_single_cmin_mut(gd) = *cmin;
            }
        } else {
            for r in 0..cnt as usize {
                let rv = CRowVer {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    xmin: unsafe { *xmin.add(r) },
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    cmin: unsafe { *cmin.add(r) },
                };
                append_pod_buf(st_ref.vers, &rv)?;
            }
        }
    }
    Ok(())
}

fn append_pod_buf<T>(buf: *mut CPartBuf, val: &T) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: appends `size_of::<T>()` bytes from `val` into `buf`.
        unsafe {
            sift_r3_gpw_buf_append_try(
                buf,
                (val as *const T).cast(),
                core::mem::size_of::<T>() as u64,
                eb,
            )
        }
    })
}
