use crate::keycols::gorder_point::GORD_AUTO_ROWS;
use crate::leaf::helpers::index_attribute;
use crate::leaf::pg;
use crate::table::col::api::SiftColDef;
use crate::table::col::gorder::meta::{sift_cgord_leaf_ok, sift_cgord_leaf_time};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use std::ffi::CString;
const SIFT_COL_AUTO_PATHS_SAMPLE: i64 = 2000;
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, JSONBOID, TIMESTAMPOID, TIMESTAMPTZOID};
pub(crate) unsafe fn sift_r3_kc_leaf_name(
    index: *mut sift_abi::HostRel,
    attno: i16,
) -> *const c_char {
    unsafe { pg::attname(index.cast(), i64::from(attno)) as *const c_char }
}
pub(crate) unsafe fn sift_r3_kc_heap_attno(
    index: *mut sift_abi::HostRel,
    d: *const SiftColDef,
) -> i16 {
    unsafe { pg::attno(d.cast_mut().cast(), index.cast()) as i64 as i16 }
}
pub(crate) use self::sift_r3_kc_leaf_name as sift_r3_kc_attr_name;
pub(crate) unsafe fn sift_r3_kc_attr_type(index: *mut sift_abi::HostRel, attno: i16) -> u32 {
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
unsafe fn sampled_density(heap: *mut HostRel, nblocks: u32) -> Result<f64, SiftError> {
    unsafe {
        let strat = pg::bulk_strategy()?;
        let step = (nblocks / 32).max(1);
        let (mut rows, mut pages, mut blkno) = (0.0f64, 0u32, 0u32);
        let res = (|| -> Result<(), SiftError> {
            while blkno < nblocks && pages < 32 {
                rows += pg::run(|eb| pg::raw::count_page_rows(heap, u64::from(blkno), strat, eb))?
                    as f64;
                pages += 1;
                blkno = blkno.saturating_add(step);
            }
            Ok(())
        })();
        pg::release_strategy(strat);
        res?;
        Ok(if pages > 0 {
            rows / f64::from(pages)
        } else {
            0.0
        })
    }
}
pub(crate) unsafe fn sift_r3_kc_heap_rows(heap: *mut HostRel) -> Result<f64, SiftError> {
    unsafe {
        let c = pg::table_relation_estimate_size(heap.cast(), false)?;
        let nblocks = c.0 as u32;
        Ok(if c.1 {
            f64::from(nblocks) * sampled_density(heap, nblocks)?
        } else {
            c.2
        })
    }
}
pub(crate) unsafe fn sift_r3_kc_col_stats(
    heap: *mut HostRel,
    hatt: i16,
) -> Result<Option<(f64, f64, i32)>, SiftError> {
    unsafe {
        let c = pg::attribute_stats(heap.cast(), i64::from(hatt))?;
        if c.0 == 0 {
            return Ok(None);
        }
        let mut nd = c.5;
        if nd < 0.0 {
            nd = -nd * sift_r3_kc_heap_rows(heap)?;
        }
        let cv = if c.3 { f64::from_bits(c.8) } else { 1.0 };
        Ok(Some((nd, cv, c.6 as i32)))
    }
}
pub(crate) unsafe fn sift_r3_kc_col_nullfrac(
    heap: *mut HostRel,
    hatt: i16,
) -> Result<f64, SiftError> {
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
) -> Result<Option<(f64, f64, i32)>, SiftError> {
    if hatt != 0 {
        unsafe { sift_r3_kc_col_stats(heap, hatt) }
    } else {
        Ok(None)
    }
}
pub(crate) unsafe fn sift_r3_kc_est_index_bytes(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<f64, SiftError> {
    unsafe {
        let info = pg::keycols_info(index)?;
        let mut bytes = 0.0f64;
        for i in 0..info.indnatts {
            let (_, q) = index_attribute(index, i64::from(i));
            let (hatt, attlen, attbyval) = (q.1 as i16, q.2 as i16, q.3);
            if let Some((d, _corr, width)) = kc_col_stats_or_none(heap, hatt)? {
                let hr = sift_r3_kc_heap_rows(heap)?;
                bytes += est_col_bytes_calc(hr, attbyval, d, width);
            } else {
                bytes += if attlen > 0 { f64::from(attlen) } else { 32.0 };
            }
        }
        Ok(bytes)
    }
}
pub(crate) unsafe fn sift_r3_kc_analyze_if_unknown(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        let (_, q) = index_attribute(index, 0);
        let (hatt0, indnatts) = (q.1 as i16, q.6 as i32);
        let c = pg::run(|eb| {
            pg::raw::catalog_write_ok(heap.cast(), index.cast(), i64::from(hatt0), eb)
        })?;
        if c.0 == 0 || sift_r3_kc_heap_rows(heap)? < GORD_AUTO_ROWS {
            return Ok(());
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
            let ac = pg::run(|eb| pg::raw::quote_identifier(heap, i64::from(att), eb))?;
            let aname = CStr::from_ptr(ac as *const c_char).to_string_lossy();
            cmd.push_str(sep);
            cmd.push_str(&aname);
            sep = ", ";
        }
        cmd.push(')');
        let Ok(cs) = CString::new(cmd) else {
            return Ok(());
        };
        pg::run(|eb| pg::raw::spi_connect(cs.as_ptr().cast_mut().cast(), eb))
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
    *arrlen_mode = c.5 as i32;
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
) -> Result<(*mut HostRel, bool), SiftError> {
    let c = unsafe { pg::run(|eb| pg::raw::sample_open(index.cast(), push_snap, eb))? };
    Ok((c.0.cast(), c.1))
}
pub(crate) unsafe fn sift_r3_kc_close_heap(
    heap: *mut HostRel,
    pop_snap: bool,
) -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::sample_close(pop_snap, heap, eb)) }
}
pub(crate) unsafe fn sift_r3_kc_redecide_notice(
    index: *mut HostRel,
    what: *const c_char,
) -> Result<(), SiftError> {
    unsafe { pg::keycols_error(index.cast(), what.cast_mut().cast()) }
}
pub(crate) unsafe fn sift_r3_kc_auto_paths_jsonb(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const c_void,
    buf: *mut c_char,
    cap: usize,
) -> Result<usize, SiftError> {
    unsafe {
        let (_, q0) = index_attribute(index, 0);
        let indnkeyatts = q0.7 as i32;
        let mut spec = Vec::<u8>::new();
        let (mut ncols, mut ngroups) = (0, 0);
        for i in 0..indnkeyatts {
            let (typid, q) = index_attribute(index, i64::from(i));
            let hatt = q.1 as i16;
            if typid != JSONBOID || hatt == 0 {
                continue;
            }
            let c = pg::run(|eb| {
                pg::raw::col_suggest_spec(
                    heap,
                    i64::from(hatt),
                    q.4.cast(),
                    SIFT_COL_AUTO_PATHS_SAMPLE,
                    (&raw mut ncols).cast(),
                    (&raw mut ngroups).cast(),
                    sample.cast_mut().cast(),
                    eb,
                )
            })?;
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
        if n > 0 {
            ptr::copy_nonoverlapping(spec.as_ptr(), buf.cast::<u8>(), n);
        }
        Ok(n)
    }
}
pub(crate) unsafe fn sift_r3_kc_unique_corr(
    heap: *mut HostRel,
    hatt: i16,
) -> Result<bool, SiftError> {
    let c = unsafe { pg::attribute_stats(heap.cast(), i64::from(hatt))? };
    Ok(if c.0 != 0 && c.3 {
        f64::from_bits(c.8) >= 0.9
    } else {
        true
    })
}
pub(crate) unsafe fn sift_r3_kc_heap_nblocks(heap: *mut HostRel) -> Result<u32, SiftError> {
    Ok(unsafe { pg::table_relation_estimate_size(heap.cast(), false)? }.0 as u32)
}
pub(crate) unsafe fn sift_r3_kc_arrlen_has_array(index: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        let (_, q0) = index_attribute(index, 0);
        for i in 0..(q0.7 as i32) {
            let (ty, q) = index_attribute(index, i64::from(i));
            if pg::run(|eb| pg::raw::col_is_array_type(u64::from(ty), q.4.cast(), eb))?.1 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub(crate) unsafe fn sift_r3_kc_group_btree(
    heap: *mut HostRel,
    index: *mut HostRel,
    hatt: i16,
) -> Result<(u32, *const c_char), SiftError> {
    unsafe {
        let info = pg::keycols_info(index)?;
        let mut orders = Vec::<i16>::new();
        let sr = &*info.schema;
        for d in sift_pg_base::guard::opt_slice(sr.cols, sr.ncols.max(0) as usize) {
            let att = sift_r3_kc_heap_attno(index, d);
            if d.parent < 0
                && att != 0
                && sift_cgord_leaf_ok(info.schema, d)
                && sift_cgord_leaf_time(d)
            {
                orders.push(att);
            }
        }
        let mut oids = [0u32; 256];
        let lc = pg::run(|eb| {
            pg::raw::relation_get_index_list(heap, oids.as_mut_ptr().cast(), oids.len() as i64, eb)
        })?;
        for &oid in &oids[..(lc as usize)] {
            let ic = pg::run(|eb| pg::raw::search_sys_cache1(u64::from(oid), eb))?;
            if ic.0 != 0 {
                let (k0, k1) = (ic.1 as i16, ic.2 as i16);
                if (k0 == hatt && orders.contains(&k1)) || (k1 == hatt && orders.contains(&k0)) {
                    return Ok((oid, ic.3.cast()));
                }
            }
        }
        Ok((0, ptr::null()))
    }
}
pub(crate) unsafe fn sift_r3_kc_text_loc_cmp(
    index: *mut HostRel,
    attno: i16,
) -> Result<bool, SiftError> {
    Ok(unsafe { pg::varstr_cmp(index.cast(), i64::from(attno))? } != 0)
}
pub(crate) unsafe fn sift_r3_kc_int_range_bits(
    heap: *mut HostRel,
    hatt: i16,
) -> Result<(i16, f64), SiftError> {
    let c = unsafe { pg::attribute_stats(heap.cast(), i64::from(hatt))? };
    let attlen = c.1 as i16;
    let mut bits = f64::from(attlen) * 8.0;
    if c.0 != 0 && c.4 {
        bits = bits.min((c.10 as f64 - c.9 as f64 + 2.0).log2());
    }
    Ok((attlen, bits))
}
pub(crate) unsafe fn sift_r3_kc_point_base_bytes(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<f64, SiftError> {
    unsafe {
        let info = pg::keycols_info(index)?;
        let (sr, mut bytes) = (&*info.schema, 0.4f64);
        for i in 0..info.indnatts {
            let (typid, q) = index_attribute(index, i64::from(i));
            let (hatt, attlen, attbyval, mut paths) = (q.1 as i16, q.2 as i16, q.3, 0i32);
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
            let Some((d, corr, width)) = kc_col_stats_or_none(heap, hatt)? else {
                bytes += if attlen > 0 { f64::from(attlen) } else { 16.0 };
                continue;
            };
            if attbyval && attlen > 0 && typid != FLOAT4OID && typid != FLOAT8OID {
                if corr >= 0.9 {
                    bytes += 1.5;
                } else {
                    let (_, bits) = sift_r3_kc_int_range_bits(heap, hatt)?;
                    bytes += (bits / 8.0).min(f64::from(attlen));
                }
            } else {
                let hr = sift_r3_kc_heap_rows(heap)?;
                bytes += est_col_bytes_calc(hr, attbyval, d, width).max(1.0);
            }
        }
        Ok(bytes)
    }
}
pub(crate) unsafe fn sift_r3_kc_heap_tuples_est(
    heap: *mut HostRel,
) -> Result<f64, sift_host::SiftError> {
    let c = unsafe { pg::table_relation_estimate_size(heap.cast(), true) }?;
    Ok(c.2)
}
pub(crate) use crate::keycols::pg_sample::*;
