//! Rust orchestration for Format 1 keycols PG stats, estimation, ANALYZE,
//! cube/rows/array sampling, and C API exports (moved out of `f1_pg_keycols.c`
//! and `f1_pg_wbuf.c`).

use crate::leaf::helpers::{cpg_out, index_attribute};
use crate::leaf::pg;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::keycols::gorder_point::GORD_AUTO_ROWS;

use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::gorder::meta::{sift_cgord_leaf_ok, sift_cgord_leaf_time};

const SIFT_COL_AUTO_PATHS_SAMPLE: i64 = 2000;
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, JSONBOID, TIMESTAMPOID, TIMESTAMPTZOID};

pub(crate) unsafe fn sift_r3_kc_leaf_name(
    index: *mut sift_abi::HostRel,
    attno: i16,
) -> *const c_char {
    // SAFETY: non-throwing relcache read.
    unsafe { pg::attname(index.cast(), i64::from(attno)) as *const c_char }
}

pub(crate) unsafe fn sift_r3_kc_heap_attno(
    index: *mut sift_abi::HostRel,
    d: *const SiftColDef,
) -> i16 {
    // SAFETY: non-throwing relcache read.
    unsafe { pg::attno(d.cast_mut().cast(), index.cast()) as i64 as i16 }
}

pub(crate) unsafe fn sift_r3_kc_attr_name(heap: *mut HostRel, hatt: i16) -> *const c_char {
    // SAFETY: same TupleDesc attribute name lookup as `leaf_name`.
    unsafe { sift_r3_kc_leaf_name(heap, hatt) }
}

pub(crate) unsafe fn sift_r3_kc_attr_type(index: *mut sift_abi::HostRel, attno: i16) -> u32 {
    // SAFETY: non-throwing relcache read.
    unsafe { pg::atttypid(index.cast(), i64::from(attno)) as u32 }
}

pub(crate) unsafe fn sift_r3_kc_is_fk(
    heap: *mut HostRel,
    hatt: i16,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::attr_is_unique(false, heap, i64::from(hatt)) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn sift_r3_kc_is_unique(
    heap: *mut HostRel,
    hatt: i16,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::attr_is_unique(true, heap, i64::from(hatt)) }?;
    Ok(c != 0)
}

unsafe fn sampled_density(
    heap: *mut HostRel,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> Result<f64, SiftStatus> {
    let strat = pg::checked(unsafe { pg::raw::bulk_strategy(err) })?;
    let step = (nblocks / 32).max(1);
    let mut rows = 0.0f64;
    let mut pages = 0u32;
    let mut blkno = 0u32;
    let mut res = Ok(0.0f64);
    while blkno < nblocks && pages < 32 {
        let (st, c) = unsafe { pg::raw::count_page_rows(heap, u64::from(blkno), strat, err) };
        if st != SiftStatus::Ok {
            res = Err(st);
            break;
        }
        rows += c as f64;
        pages += 1;
        blkno = blkno.saturating_add(step);
    }

    unsafe { pg::release_strategy(strat) };
    res.map(|_| {
        if pages > 0 {
            rows / f64::from(pages)
        } else {
            0.0
        }
    })
}

pub(crate) unsafe fn sift_r3_kc_heap_rows(
    heap: *mut HostRel,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c =
        crate::pg_value!(unsafe { pg::raw::table_relation_estimate_size(heap.cast(), false, err) });
    let nblocks = c.0 as u32;
    let val = if c.1 {
        match unsafe { sampled_density(heap, nblocks, err) } {
            Ok(d) => f64::from(nblocks) * d,
            Err(st) => return st,
        }
    } else {
        c.2
    };
    // SAFETY: valid out pointer.
    unsafe { *out = val };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_col_stats(
    heap: *mut HostRel,
    hatt: i16,
    ndistinct: *mut f64,
    corr: *mut f64,
    width: *mut i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = crate::pg_value!(pg::raw::attribute_stats(heap.cast(), i64::from(hatt), err));
        if c.0 == 0 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let mut nd = c.5;
        if nd < 0.0 {
            let mut hr = 0.0f64;
            crate::try_status!(sift_r3_kc_heap_rows(heap, &mut hr, err));
            nd = -nd * hr;
        }
        let cv = if c.3 { f64::from_bits(c.8) } else { 1.0 };

        *ndistinct = nd;
        *width = c.6 as i32;
        *corr = cv;
        *ok_out = true;

        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_kc_col_nullfrac(
    heap: *mut HostRel,
    hatt: i16,
) -> Result<f64, sift_host::SiftError> {
    let c = unsafe { pg::attribute_stats(heap.cast(), i64::from(hatt)) }?;
    Ok(if c.0 != 0 { c.7 } else { 0.0 })
}

fn est_col_bytes_calc(heap_rows: f64, attbyval: bool, d: f64, width: i32) -> f64 {
    let w = f64::from(width);
    let var_part = if attbyval {
        0.0
    } else {
        w * d / heap_rows.max(1.0)
    };
    w.min(d.max(2.0).log2() / 8.0 + var_part)
}

unsafe fn kc_col_stats_or_none(
    heap: *mut HostRel,
    hatt: i16,
    err: *mut SiftErrBuf,
) -> Result<(f64, f64, i32, bool), SiftStatus> {
    let (mut d, mut corr, mut width, mut ok) = (0.0, 0.0, 0, false);
    if hatt != 0 {
        let st = unsafe {
            sift_r3_kc_col_stats(heap, hatt, &mut d, &mut corr, &mut width, &mut ok, err)
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    Ok((d, corr, width, ok))
}

pub(crate) unsafe fn sift_r3_kc_est_index_bytes(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let info = match pg::checked(unsafe { pg::raw::keycols_info(index, err) }) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut bytes = 0.0f64;
    for i in 0..info.indnatts {
        let (_, q) = unsafe { index_attribute(index, i64::from(i)) };
        let hatt = q.1 as i16;
        let attlen = q.2 as i16;
        let attbyval = q.3;
        let (d, _corr, width, ok) = match unsafe { kc_col_stats_or_none(heap, hatt, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            bytes += if attlen > 0 { f64::from(attlen) } else { 32.0 };
        } else {
            let mut hr = 0.0;
            // SAFETY: compute heap rows.
            crate::try_status!(unsafe { sift_r3_kc_heap_rows(heap, &mut hr, err) });
            bytes += est_col_bytes_calc(hr, attbyval, d, width);
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *out = bytes };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_analyze_if_unknown(
    heap: *mut HostRel,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (_, q) = index_attribute(index, 0);
        let hatt0 = q.1 as i16;
        let indnatts = q.6 as c_int;
        let (st, c) = pg::raw::catalog_write_ok(heap.cast(), index.cast(), i64::from(hatt0), err);
        if st != SiftStatus::Ok || c.0 == 0 {
            return st;
        }
        let mut hr = 0.0f64;
        let st = sift_r3_kc_heap_rows(heap, &mut hr, err);
        if st != SiftStatus::Ok || hr < GORD_AUTO_ROWS {
            return st;
        }
        let ns = CStr::from_ptr(c.1.cast()).to_string_lossy();
        let rel = CStr::from_ptr(c.2.cast()).to_string_lossy();
        let mut cmd = format!("ANALYZE {ns}.{rel} (");
        let mut sep = "";
        for i in 0..indnatts {
            let (_, qi) = index_attribute(index, i64::from(i));
            let att = qi.1 as i16;
            if att == 0 {
                continue;
            }
            let ac = crate::pg_value!(pg::raw::quote_identifier(heap, i64::from(att), err));
            let aname = CStr::from_ptr(ac as *const c_char).to_string_lossy();
            cmd.push_str(sep);
            cmd.push_str(&aname);
            sep = ", ";
        }
        cmd.push(')');
        let Ok(cs) = CString::new(cmd) else {
            return SiftStatus::Ok;
        };
        pg::raw::spi_connect(cs.as_ptr().cast_mut().cast(), err).0
    }
}

pub(crate) unsafe fn sift_r3_kc_set_option(
    index: *mut HostRel,
    name: *const c_char,
    value: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::col_set_option(
            index.cast(),
            name.cast_mut().cast(),
            value.cast_mut().cast(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_kc_opt_flags(
    index: *mut HostRel,
    key_order_auto: &mut bool,
    key_cut_auto: &mut bool,
    dict_lookup_auto: &mut bool,
    row_key_on: &mut bool,
    arrlen_mode: &mut c_int,
    has_scope: &mut bool,
) {
    let (sc, c) = {
        let value = unsafe { pg::index_options(index.cast()) };
        (value.0, value)
    };
    *key_order_auto = c.1;
    *key_cut_auto = c.2;
    *dict_lookup_auto = c.3;
    *row_key_on = c.4;
    *arrlen_mode = c.5 as c_int;
    *has_scope = sc != 0;
}

#[inline]
pub(crate) fn sift_r3_kc_is_time_oid(ty: u32) -> bool {
    ty == DATEOID || ty == TIMESTAMPOID || ty == TIMESTAMPTZOID
}

pub(crate) unsafe fn sift_r3_kc_try_lock_heap(
    index: *mut HostRel,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::lock_heap(index.cast()) }?;
    Ok(c != 0)
}

pub(crate) unsafe fn sift_r3_kc_open_heap(
    index: *mut HostRel,
    push_snap: bool,
    heap_out: *mut *mut HostRel,
    pushed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (st, c) = pg::raw::sample_open(index.cast(), push_snap, err);
        if st == SiftStatus::Ok {
            *heap_out = c.0.cast();
            *pushed_out = c.1;
        }
        st
    }
}

pub(crate) unsafe fn sift_r3_kc_close_heap(
    heap: *mut HostRel,
    pop_snap: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::sample_close(pop_snap, heap, err) }.0
}

pub(crate) unsafe fn sift_r3_kc_redecide_notice(
    index: *mut HostRel,
    what: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::keycols_error(index.cast(), what.cast_mut().cast()) }
}

pub(crate) unsafe fn sift_r3_kc_ktab_spec(
    schema: *const SiftColSchema,
    spec: *mut crate::pagg::types::SiftCPaggSpecC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::ktab_spec(schema.cast_mut().cast(), spec.cast()) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_kc_auto_paths_jsonb(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const c_void,
    buf: *mut c_char,
    cap: usize,
    len_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (_, q0) = index_attribute(index, 0);
        let indnkeyatts = q0.7 as c_int;
        let mut spec = Vec::<u8>::new();
        let (mut ncols, mut ngroups) = (0, 0);
        for i in 0..indnkeyatts {
            let (typid, q) = index_attribute(index, i64::from(i));
            let hatt = q.1 as i16;
            if typid != JSONBOID || hatt == 0 {
                continue;
            }
            let c = crate::pg_value!(pg::raw::col_suggest_spec(
                heap,
                i64::from(hatt),
                q.4,
                SIFT_COL_AUTO_PATHS_SAMPLE,
                (&raw mut ncols).cast(),
                (&raw mut ngroups).cast(),
                sample.cast_mut(),
                err,
            ));
            let one_p = c as *const c_char;
            if !one_p.is_null() {
                let one = CStr::from_ptr(one_p).to_bytes();
                let sep_len = if spec.is_empty() { 0 } else { 2 };
                if spec.len() + sep_len + one.len() <= cap {
                    if sep_len > 0 {
                        spec.extend_from_slice(b", ");
                    }
                    spec.extend_from_slice(one);
                }
            }
        }
        let n = spec.len().min(cap);

        *len_out = n;
        if n > 0 {
            ptr::copy_nonoverlapping(spec.as_ptr(), buf.cast::<u8>(), n);
        }

        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_kc_unique_corr(
    heap: *mut HostRel,
    hatt: i16,
    follows_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::attribute_stats(heap.cast(), i64::from(hatt), err) };
    if st == SiftStatus::Ok {
        let follows = if c.0 != 0 && c.3 {
            f64::from_bits(c.8) >= 0.9
        } else {
            true
        };
        // SAFETY: valid out pointer.
        unsafe { *follows_out = follows };
    }
    st
}

pub(crate) unsafe fn sift_r3_kc_heap_nblocks(
    heap: *mut HostRel,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::table_relation_estimate_size(heap.cast(), false, err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c.0 as u32) }
}

pub(crate) unsafe fn sift_r3_kc_arrlen_has_array(
    index: *mut HostRel,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (_, q0) = unsafe { index_attribute(index, 0) };
    let indnkeyatts = q0.7 as c_int;
    let mut has = false;
    for i in 0..indnkeyatts {
        let (ty, q) = unsafe { index_attribute(index, i64::from(i)) };
        let c = crate::pg_value!(unsafe { pg::raw::col_is_array_type(u64::from(ty), q.4, err) });
        if c.1 {
            has = true;
            break;
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *has_out = has };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_group_btree(
    heap: *mut HostRel,
    index: *mut HostRel,
    hatt: i16,
    oid_out: &mut u32,
    name_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let info = match pg::checked(unsafe { pg::raw::keycols_info(index, err) }) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut orders = Vec::<i16>::new();
    // SAFETY: valid schema from `rel_info`.
    let sr = unsafe { &*info.schema };
    for d in unsafe { sift_pg_base::guard::opt_slice(sr.cols, sr.ncols.max(0) as usize) } {
        let att = unsafe { sift_r3_kc_heap_attno(index, d) };
        if d.parent < 0
            && att != 0
            && unsafe { sift_cgord_leaf_ok(info.schema, d) && sift_cgord_leaf_time(d) }
        {
            orders.push(att);
        }
    }
    let mut oids = [0u32; 256];
    let lc = crate::pg_value!(unsafe {
        pg::raw::relation_get_index_list(heap, oids.as_mut_ptr().cast(), oids.len() as i64, err)
    });
    let n = lc as usize;
    let mut found = 0u32;
    let mut fname: *const c_char = ptr::null();
    for &oid in &oids[..n] {
        let ic = crate::pg_value!(unsafe { pg::raw::search_sys_cache1(u64::from(oid), err) });
        if ic.0 != 0 {
            let k0 = ic.1 as i16;
            let k1 = ic.2 as i16;
            if (k0 == hatt && orders.contains(&k1)) || (k1 == hatt && orders.contains(&k0)) {
                found = oid;
                fname = ic.3.cast();
                break;
            }
        }
    }
    // SAFETY: valid out pointers.
    unsafe {
        *oid_out = found;
        *name_out = fname;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_text_loc_cmp(
    index: *mut HostRel,
    attno: i16,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::varstr_cmp(index.cast(), i64::from(attno)) }?;
    Ok(c != 0)
}

unsafe fn int_range_bits(
    heap: *mut HostRel,
    hatt: i16,
    err: *mut SiftErrBuf,
) -> Result<(i16, f64), SiftStatus> {
    let (st, c) = unsafe { pg::raw::attribute_stats(heap.cast(), i64::from(hatt), err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let attlen = c.1 as i16;
    let mut bits = f64::from(attlen) * 8.0;
    if c.0 != 0 && c.4 {
        bits = bits.min((c.10 as f64 - c.9 as f64 + 2.0).log2());
    }
    Ok((attlen, bits))
}

pub(crate) unsafe fn sift_r3_kc_int_range_bits(
    heap: *mut HostRel,
    hatt: i16,
    attlen_out: &mut i16,
    bits_out: &mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { int_range_bits(heap, hatt, err) } {
        Ok((len, bits)) => {
            *attlen_out = len;
            *bits_out = bits;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_kc_point_base_bytes(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: &mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let info = match pg::checked(pg::raw::keycols_info(index, err)) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let sr = &*info.schema;
        let mut bytes = 0.4f64;
        for i in 0..info.indnatts {
            let (typid, q) = index_attribute(index, i64::from(i));

            let hatt = q.1 as i16;
            let attlen = q.2 as i16;
            let attbyval = q.3;
            let mut paths = 0i32;
            if typid == JSONBOID {
                for c_idx in 0..(sr.ncols.max(0) as usize) {
                    let col = &*sr.cols.add(c_idx);
                    if col.attno == (i + 1) as i16 && col.kind == 2 {
                        paths += 1;
                    }
                }
            }
            if paths > 0 {
                bytes += f64::from(paths);
                continue;
            }
            let (d, corr, width, ok) = match kc_col_stats_or_none(heap, hatt, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if !ok {
                bytes += if attlen > 0 { f64::from(attlen) } else { 16.0 };
            } else if attbyval && attlen > 0 && typid != FLOAT4OID && typid != FLOAT8OID {
                if corr >= 0.9 {
                    bytes += 1.5;
                } else {
                    let (_, bits) = match int_range_bits(heap, hatt, err) {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                    bytes += (bits / 8.0).min(f64::from(attlen));
                }
            } else {
                let mut hr = 0.0;
                crate::try_status!(sift_r3_kc_heap_rows(heap, &mut hr, err));
                bytes += est_col_bytes_calc(hr, attbyval, d, width).max(1.0);
            }
        }
        *out = bytes;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_kc_heap_tuples_est(
    heap: *mut HostRel,
) -> Result<f64, sift_host::SiftError> {
    let c = unsafe { pg::table_relation_estimate_size(heap.cast(), true) }?;
    Ok(c.2)
}

pub(crate) use crate::keycols::pg_sample::*;
