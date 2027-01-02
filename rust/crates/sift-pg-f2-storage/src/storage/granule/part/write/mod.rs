pub mod schema;
pub(crate) use self::schema::{
    part_add_tstride_section_impl, part_encode_schema_impl, sift_r3_granule_summarize, sift_r3_part_encode_schema,
    sift_r3_row_elems_fit,
};
pub use self::schema::{
    sift_exc_classify_col, sift_granule_xid_bounds, sift_part_add_section, sift_part_compressible_bytes,
    sift_r3_part_add_tstride_section, sift_r3_part_write_rows,
};
use crate::f2::storage::abi::base::{CColIn, CGranuleDesc, CPartBuf, CPartDesc};
use crate::f2::storage::abi::granule::CGranulePartDict;
use crate::f2::storage::abi::granule::{CGranuleIn, CStringInfoData};
use crate::f2::storage::abi::granule_gp::{CR3DictEnc, col_in_key_leaf, col_in_xplen};
use crate::f2::storage::common::{invalid_err, limit_err};
use crate::f2::storage::granule::part::write_abi::*;
use crate::f2::storage::granule::part::write_stream::{
    part_rows_writer_append_impl, part_rows_writer_finish_impl, part_rows_writer_open_impl,
};
use crate::f2::storage::granule::part::{CDictsEntry, CPartDicts, CRowVer, CTStrideHeader, CTimeStride};
use crate::storage::granule::ScopeSlice;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::xid::fxid_older;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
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
    unsafe {
        let n = nv as usize;
        let nulls = opt_slice(col.isnull, n);
        z.flags = SIFT_ZONE_NONE;
        z.nnull = 0;
        if col.kind == SIFT_CELL_INT as i32 {
            let ints = opt_slice(col.i, n);
            let (mut lo, mut hi, mut any) = (i64::MAX, i64::MIN, false);
            if nulls.is_empty() {
                for &v in ints {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
                any = !ints.is_empty();
            } else {
                for (&is_null, &v) in nulls.iter().zip(ints) {
                    if is_null {
                        z.nnull += 1;
                    } else {
                        lo = lo.min(v);
                        hi = hi.max(v);
                        any = true;
                    }
                }
            }
            if any {
                z.set_i64(lo, hi);
                z.flags &= !SIFT_ZONE_NONE;
            }
        } else if col.kind == SIFT_CELL_F8 as i32 {
            let floats = opt_slice(col.f, n);
            if nulls.is_empty() {
                for &v in floats {
                    zone_add_float(z, v);
                }
            } else {
                for (&is_null, &v) in nulls.iter().zip(floats) {
                    if is_null {
                        z.nnull += 1;
                    } else {
                        zone_add_float(z, v);
                    }
                }
            }
        } else {
            for &is_null in nulls {
                if is_null {
                    z.nnull += 1;
                }
            }
        }
    }
}
fn part_put_strides(out: &mut CPartBuf, time: &CColIn, cnt: c_int) -> Result<(), SiftError> {
    unsafe {
        let nulls = opt_slice(time.isnull, cnt as usize);
        let times = opt_slice(time.i, cnt as usize);
        for from in (0..cnt).step_by(SIFT_TSTRIDE_ROWS as usize) {
            let mut st = CTimeStride { time_min: i64::MAX, time_max: i64::MIN };
            let end = (from + SIFT_TSTRIDE_ROWS).min(cnt);
            for r in from as usize..end as usize {
                if nulls.is_empty() || !nulls[r] {
                    let v = times[r];
                    st.time_min = st.time_min.min(v);
                    st.time_max = st.time_max.max(v);
                }
            }
            sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(out, core::slice::from_ref(&st)))?;
        }
        Ok(())
    }
}
#[inline]
fn value_string_bytes(col: &CColIn, v: u32) -> u64 {
    unsafe {
        let n = v as usize + 1;
        let sl = opt_slice(col.slen, n).last().copied().unwrap_or_default() as u64;
        let xl = col_in_xplen(col, n).last().copied().unwrap_or_default() as u64;
        sl + xl
    }
}
fn row_string_bytes(rows: &CRows, r: c_int) -> u64 {
    unsafe {
        let cols = opt_slice(rows.cols, rows.ncols as usize);
        let mut bytes = 0u64;
        for col in cols {
            if !col.eoff.is_null() {
                continue;
            }
            if col.group1 > 0 {
                let eoff = cols[col.group1 as usize - 1].eoff;
                if !eoff.is_null() {
                    let offsets = opt_slice(eoff, rows.nrows as usize + 1);
                    let (e0, e1) = (offsets[r as usize], offsets[r as usize + 1]);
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
}
#[inline]
fn slice_len(cols: &[CColIn], c: usize, cnt: c_int) -> c_int {
    let group = cols[c].group1;
    if group <= 0 {
        return cnt;
    }
    let offsets = unsafe { opt_slice(cols[group as usize - 1].eoff, cnt as usize + 1) };
    (offsets[cnt as usize] - offsets[0]) as i32
}
pub(crate) fn row_elems_fit_impl(n: u64) -> Result<(), SiftError> {
    if n > (SIFT_GRANULE_ROWS as u64) {
        return Err(limit_err(
            format!("sift: a row has more than {SIFT_GRANULE_ROWS} elements in one array of objects"),
            "Take the array out of the paths of the index.",
        ));
    }
    Ok(())
}
pub fn rows_granule_len_impl(rows: &CRows, from: c_int) -> Result<c_int, SiftError> {
    unsafe {
        let mut to = from;
        let mut cap = rows.nrows;
        let mut bytes = 0u64;
        let gends = rows.granule_ends;
        if !gends.is_null() {
            let ngends = rows.ngranule_ends as usize;
            for &ge in sift_pg_base::guard::opt_slice(gends, ngends) {
                if ge > from as u32 {
                    cap = cap.min(ge as i32);
                    break;
                }
            }
        }
        let max_rows = sift_r3_gpw_f2_granule_rows();
        let max_bytes =
            crate::c::limit_of(c"granule_bytes_max", (crate::f2::storage::common::MAX_ALLOC_SIZE / 4) as i64) as u64;
        let nc = rows.ncols as usize;
        let nrows = rows.nrows as usize;
        let cols = opt_slice(rows.cols, nc);
        let lim = cap.min(from + max_rows);
        fn push_lens<'a>(inline: &mut [&'a [u32]; 8], n: &mut usize, spill: &mut Vec<&'a [u32]>, slice: &'a [u32]) {
            if *n < inline.len() {
                inline[*n] = slice;
                *n += 1;
            } else {
                if spill.is_empty() {
                    spill.extend_from_slice(inline);
                }
                spill.push(slice);
            }
        }
        let mut flat_inline: [&[u32]; 8] = [&[]; 8];
        let mut flat_inline_n = 0usize;
        let mut flat_spill: Vec<&[u32]> = Vec::new();
        let mut has_groups = false;
        for col in cols {
            if !col.eoff.is_null() {
                has_groups = true;
                continue;
            }
            if col.group1 > 0 && !cols[col.group1 as usize - 1].eoff.is_null() {
                has_groups = true;
                continue;
            }
            if !col.slen.is_null() {
                push_lens(&mut flat_inline, &mut flat_inline_n, &mut flat_spill, opt_slice(col.slen, nrows));
            }
            let xplen = col_in_xplen(col, nrows);
            if !xplen.is_empty() {
                push_lens(&mut flat_inline, &mut flat_inline_n, &mut flat_spill, xplen);
            }
        }
        if !has_groups {
            let flat_lens: &[&[u32]] = if flat_spill.is_empty() { &flat_inline[..flat_inline_n] } else { &flat_spill };
            if flat_lens.is_empty() {
                to = lim;
            } else if let [only] = flat_lens {
                let start = from as usize;
                let end = lim as usize;
                for (off, &len) in only[start..end].iter().enumerate() {
                    bytes += u64::from(len);
                    if off > 0 && bytes > max_bytes {
                        break;
                    }
                    to = from + off as i32 + 1;
                }
            } else {
                for cur in from..lim {
                    let cu = cur as usize;
                    for lens in flat_lens {
                        bytes += u64::from(lens[cu]);
                    }
                    if cur > from && bytes > max_bytes {
                        break;
                    }
                    to = cur + 1;
                }
            }
        } else {
            for cur in from..lim {
                let fits = cols.iter().all(|col| {
                    let offsets = opt_slice(col.eoff, nrows + 1);
                    offsets.is_empty()
                        || u64::from(offsets[cur as usize + 1] - offsets[from as usize]) <= SIFT_GRANULE_ROWS as u64
                });
                bytes += row_string_bytes(rows, cur);
                if !fits || (cur > from && bytes > max_bytes) {
                    break;
                }
                to = cur + 1;
            }
        }
        if to == from {
            row_elems_fit_impl((SIFT_GRANULE_ROWS as u64) + 1)?;
        }
        Ok(to - from)
    }
}
fn adopted_str_dict(adopt: Option<&CPartDicts>, col: c_int) -> Option<&CGranulePartDict> {
    let adopt = adopt?;
    unsafe { opt_slice(adopt.d, adopt.n as usize) }
        .iter()
        .find(|pd| i32::from(pd.col) == col && u16::from(pd.kind) == SIFT_DICT_KIND_STR && pd.n > 0)
        .map(|pd| unsafe { &*ptr::from_ref(pd).cast() })
}
fn part_dict_encs(rows: &CRows) -> Result<Option<ScopeSlice<Option<PgRef<'_, CR3DictEnc>>>>, SiftError> {
    unsafe {
        let cols = opt_slice(rows.cols, rows.ncols as usize);
        let mut slots = ScopeSlice::filled(cols.len(), None)?;
        for (c, col) in cols.iter().enumerate() {
            let mut d = PgRef::from_raw(col.pdict.cast::<CR3DictEnc>());
            if d.is_none() {
                let count = if col.group1 > 0 {
                    let offsets = opt_slice(cols[col.group1 as usize - 1].eoff, rows.nrows as usize + 1);
                    offsets[rows.nrows as usize] as i32
                } else {
                    rows.nrows
                };
                if rows.adopt_str_dicts {
                    let adopted = adopted_str_dict(rows.adopt_dicts.cast::<CPartDicts>().as_ref(), c as i32);
                    d = crate::f2::storage::granule::enc_str::dict::dict_enc_adopt_impl(col, count, adopted)?;
                }
                if d.is_none() {
                    d = crate::f2::storage::granule::enc_str::dict::sift_r3_dict_enc_build(col, count)?;
                }
            }
            slots[c] = d;
        }
        if slots.iter().all(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(slots))
    }
}
pub(crate) unsafe fn part_put_str_dict_impl(
    sec: &mut CPartBuf,
    c: c_int,
    d: &CR3DictEnc,
    pol: &CCcPolicy,
) -> Result<CDictsEntry, SiftError> {
    {
        let dn = d.n;
        let nchunks = dn.div_ceil(SIFT_DICTS_CHUNK);

        let off = sec.len;
        let mut ent =
            CDictsEntry { col: c as u16, nchunks: dict_pack_nc(SIFT_DICT_KIND_STR, nchunks), n: dn, off, len: 0 };
        for from in (0..dn).step_by(SIFT_DICTS_CHUNK as usize) {
            let cnt = SIFT_DICTS_CHUNK.min(dn - from);
            host_result!(sift_r3_gpw_put_str_dict_chunk_try(sec, d, from, cnt, Some(pol)))?;
        }
        ent.len = sec.len - ent.off;
        Ok(ent)
    }
}
fn put_dicts(
    rows: &CRows,
    tier: c_int,
    dicts: &[Option<PgRef<'_, CR3DictEnc>>],
    pc: &CPartCodecs,
    sec: &mut CPartBuf,
) -> Result<(), SiftError> {
    unsafe {
        let nc = rows.ncols as usize;
        let nd = pc.nentries as usize + dicts.iter().flatten().count();
        let mut pol = CCcPolicy::default();
        crate::f2::storage::granule::enc::cc_policy_tier_impl(&mut *(&raw mut pol).cast(), tier, rows.compress_alg);
        let mut entries = Vec::with_capacity(nd);
        let hdr = [nd as u32, 0u32];
        host_result!(sift_r3_gpw_buf_append_try(sec, &hdr))?;
        let size = nd * core::mem::size_of::<CDictsEntry>();
        host_result!(sift_r3_gpw_buf_zero_try(sec, size as u64))?;
        let raw = opt_slice(pc.raw, nc);
        let cdict = opt_slice(pc.cdict, nc);
        let lengths = opt_slice(pc.rawlen, nc);
        let fsst = opt_slice(pc.fsst, nc);
        for c in 0..nc {
            if let Some(dict) = dicts.get(c).copied().flatten() {
                entries.push(part_put_str_dict_impl(sec, c as i32, &*dict.as_ptr(), &pol)?);
            } else if !raw[c].is_null() {
                let is_zstd = !cdict[c].is_null();
                let kind = if is_zstd { SIFT_DICT_KIND_ZSTD } else { SIFT_DICT_KIND_FSST };
                let rawlen = lengths[c];
                let n = if is_zstd { rawlen } else { sift_r3_gpw_fsst_nsym(&*fsst[c].cast()) };
                entries.push(CDictsEntry {
                    col: c as u16,
                    nchunks: dict_pack_nc(kind, 0),
                    n,
                    off: sec.len,
                    len: rawlen as u64,
                });
                host_result!(sift_r3_gpw_buf_append_try(sec, opt_slice(raw[c].cast::<u8>(), rawlen as usize)))?;
                host_result!(sift_r3_gpw_buf_pad8_try(sec))?;
            }
        }
        if entries.len() != nd {
            return Err(invalid_err("dictionary count does not match the section header"));
        }
        sift_pg_base::guard::copy_opt(entries.as_ptr().cast::<u8>(), sec.data.add(8), size);
        Ok(())
    }
}
fn single_xact(xmin: &[u32], cmin: &[u32]) -> bool {
    xid_is_normal(xmin[0]) && xmin.iter().all(|&x| x == xmin[0]) && cmin.iter().all(|&c| c == cmin[0])
}
pub(crate) fn granule_summarize_impl(
    g: u32,
    cnt: c_int,
    gi_ref: &CGranuleIn,
    columns: &[CColIn],
    rec: &[u8],
    gd: &mut CGranuleDesc,
    tix: &mut CTidIndexEntry,
    tid_end: &mut u32,
    zones: &mut [CZone],
    range_types: &[u32],
    time_col: c_int,
    tstride_off: &mut u32,
    xmin: &[u32],
    cmin: &[u32],
    dictionaries: &[Option<PgRef<'_, CR3DictEnc>>],
    st_ref: &mut CGranuleSummaryState,
) -> Result<(), SiftError> {
    unsafe {
        let nc = columns.len() as i32;
        st_ref.pmin = fxid_older(st_ref.pmin, gi_ref.min_xid);
        if st_ref.pmax == 0 || gi_ref.max_xid > st_ref.pmax {
            st_ref.pmax = gi_ref.max_xid;
        }
        tix.tid_min = gd.tid_min;
        tix.tid_max = gd.tid_max;
        tix.blk_bloom = 0;
        *tid_end = sift_r3_gpw_granule_tid_end(rec.as_ptr().cast());
        for &tid in opt_slice(gi_ref.tid, cnt as usize) {
            tix.blk_bloom |= tid_block_bit(tid);
        }
        for (c, col) in columns.iter().enumerate() {
            let z = &mut zones[c];
            let nv = slice_len(columns, c, cnt);
            let cref_ptr = rec.as_ptr().add(16 + (c + 1) * 16);
            let (enc, cref_len) =
                (cref_ptr.add(8).cast::<u16>().read_unaligned(), cref_ptr.add(4).cast::<u32>().read_unaligned());
            zone_of_values(z, col, nv);
            let promo = (*ptr::from_ref(col).cast::<crate::f2::storage::abi::structs::CSiftColIn>()).promo;
            if let Some(promotion) = promo.as_ref() {
                let pkind = promotion.kind;
                if pkind != SIFT_PROMO_PREFIX_INT && (enc & SIFT_ENC_MASK) == SIFT_CENC_STR_PROMO {
                    sift_pg_base::host_result!(sift_r3_gpw_promo_zone_try(promo, col, cnt, core::ptr::from_mut(z)))?;
                }
            }
            if (enc & SIFT_ENC_KEY_ALL_ABSENT) != 0 {
                z.flags |= SIFT_ZONE_KEY_ALL_ABSENT;
            }
            if (enc & SIFT_ENC_KEY_ALL_PRESENT) != 0 {
                z.flags |= SIFT_ZONE_KEY_ALL_PRESENT;
            }
            if col_in_key_leaf(col) && (enc & SIFT_ENC_KEY_ANY) != 0 {
                if !opt_slice(col.tag, nv as usize).contains(&SIFT_COLTAG_UNSURE) {
                    z.flags |= SIFT_ZONE_KEY_EXACT;
                }
            }
            if !st_ref.col_stats.is_null() {
                let d = dictionaries.get(c).copied().flatten().as_ptr();
                sift_pg_base::host_result!(sift_r3_gpw_col_stats_granule_try(
                    st_ref.col_stats.cast(),
                    c as i32,
                    col,
                    nv,
                    z.nnull,
                    cref_ptr.cast(),
                    d.cast()
                ))?;
            }
            if col.kind != (SIFT_CELL_STR as i32) || col.hint != SIFT_CHINT_UUID {
                st_ref.comp_bytes += cref_len as u64;
            }
        }
        if !st_ref.mstats.is_null() {
            sift_pg_base::host_result!(sift_r3_gpw_mstats_granule_try(st_ref.mstats, columns.as_ptr(), nc, cnt))?;
        }
        if !st_ref.agg_totals.is_null() {
            sift_pg_base::host_result!(sift_r3_gpw_agg_totals_add_try(
                st_ref.agg_totals,
                g,
                cnt,
                nc,
                columns.as_ptr()
            ))?;
        }
        if !range_types.is_empty() {
            crate::f2::storage::granule::put::sift_rs_range_zone_build(
                &mut *st_ref.range_zones,
                g,
                cnt,
                columns,
                range_types,
            )?;
        }
        *tstride_off = ((&*st_ref.tstride).len / core::mem::size_of::<CTimeStride>() as u64) as u32;
        if time_col > 0 {
            part_put_strides(&mut *st_ref.tstride, &columns[time_col as usize - 1], cnt)?;
        }
        for (c, col) in columns.iter().enumerate() {
            if !col.tag.is_null() {
                let mut n_entries = 0u32;
                let nv = slice_len(columns, c, cnt);
                let cf = sift_exc_classify_col(&*col, nv, &mut n_entries);
                if n_entries > 0 {
                    let es = CVariantExcSummary { granule: g, col: c as u16, class_flags: cf, n_entries, _pad: 0 };
                    append_pod_buf(&mut *st_ref.excs, &es)?;
                }
            }
        }
        if !gi_ref.all_frozen {
            st_ref.unfrozen = true;
            if single_xact(xmin, cmin) {
                gd.flags |= SIFT_GDESC_SINGLE_XACT;
                gd.single_cmin = cmin[0];
            } else {
                for r in 0..cnt as usize {
                    let rv = CRowVer { xmin: xmin[r], cmin: cmin[r] };
                    append_pod_buf(&mut *st_ref.vers, &rv)?;
                }
            }
        }
        Ok(())
    }
}
fn append_pod_buf<T>(buf: &mut CPartBuf, val: &T) -> Result<(), SiftError> {
    host_result!(sift_r3_gpw_buf_append_try(buf, core::slice::from_ref(val)))
}
