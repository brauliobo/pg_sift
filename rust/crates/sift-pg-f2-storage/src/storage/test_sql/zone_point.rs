//! SQL test harnesses for `format`, `vis`, `zone`, `tid_offsets`, and `point_dir`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of, zeroed};
use core::{ptr, slice};

use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_part::point_dir::{PointCol, PointHdr};
use sift_host::SiftError;

use crate::f2::storage::abi::base::{
    CColDef, CColPred, CColValue, SEC_GRANULES, SEC_ZONES, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_CHINT_UUID, pg_free,
};
use crate::f2::storage::abi::granule::{
    CChunkRef, CGranuleHeader, CStringInfoData, CZone, sift_f2d_gran_sb_init,
};
use crate::f2::storage::abi::structs::CSiftColIn;
use crate::f2::storage::l0::zone_verdict::{ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::part::point_dir::{sift_rs_point_dir_build, sift_rs_point_dir_open};
use crate::f2::storage::part::tid::sift_rs_tid_hash_stats;
use crate::f2::storage::test_sql::common::{
    col_def_label, for_each_part_rs, open_idx_share_nolock, part_granule_dir_rs, part_open_desc_rs,
    part_open_rs, part_read_bytes_rs, part_read_sec_bytes_rs, part_section_rs, part_tid_ends_rs,
    splitmix_next,
};
use crate::f2::storage::test_sql::host::{
    F2tCall, SqlRet, arg_array_copy, arg_bool, arg_f64, arg_i32, arg_i64, arg_string, check_st,
    err_msg, err_param, host_call, pg_xact_ctx,
};

const F2T_POINT_MIN_ROWS: i32 = 16384;
use crate::f2::storage::abi::consts::F2T_POINT_ROW_BITS;
const F2T_POINT_MAX_COMP: usize = 4;
use crate::f2::storage::abi::consts::{F2T_POINT_MAGIC, F2T_POINT_NO_LEAF, F2T_POINT_VERSION};
const F2T_PK_INT64: u8 = 1;
const F2T_PK_UUID16: u8 = 2;
const F2T_PK_TEXT: u8 = 3;
const F2T_PK_COMPOSITE: u8 = 4;
const F2T_PCOL_UNIQUE: u8 = 1;
const F2T_COLS_INT: u8 = 1;
const F2T_COLS_F8: u8 = 3;
const F2T_COLT_INT8: u8 = 4;
const F2T_COLT_FLOAT8: u8 = 6;
const F2T_COLK_SCALAR: u8 = 1;

pub use crate::f2::storage::test_sql::format_vis_zone::CF2tColSchema;

#[repr(C)]
struct CF2tRows {
    nrows: c_int,
    ncols: c_int,
    tid: *const u64,
    xmin: *const u32,
    cmin: *const u32,
    cols: *const CSiftColIn,
    keys: *const c_void,
    sort_cols: *const u16,
    sort_flags: *const u8,
    nsort: c_int,
    _pad0: u32,
    key_lo: *const u8,
    key_hi: *const u8,
    preagg: bool,
    defer_preagg: bool,
    _pad1: [u8; 6],
    preagg_decl: *const c_void,
    derived: *const c_void,
    preagg_share: *const c_void,
    map_key: *const bool,
    time_col: c_int,
    time_cols: [c_int; 2],
    _pad2: u32,
    kll: *const c_void,
    skip_decl: *const u8,
    col_ids: *const c_void,
    ncol_ids: c_int,
    _pad3: u32,
}

/* ---- zone ---- */

fn verdict_name(v: ZoneVerdict) -> &'static str {
    match v {
        ZoneVerdict::ZNone => "none",
        ZoneVerdict::ZAll => "all",
        ZoneVerdict::ZMaybe => "maybe",
    }
}

fn col_rel_schema(rel: *mut HostRel) -> Result<&'static CF2tColSchema, SiftError> {
    let mut c = F2tCall::default().p(0, rel).with_i([0]);
    host_call(110, &mut c)?;
    let schema = c.p[2].cast::<CF2tColSchema>();
    if schema.is_null() {
        return Err(err_msg("missing SiftColSchema"));
    }
    // SAFETY: `schema` lives in relcache for the duration of the open relation.
    Ok(unsafe { &*schema })
}

fn leaf_of(schema: &CF2tColSchema, label: &str) -> Result<usize, SiftError> {
    let n = schema.ncols as usize;
    if n > 0 && !schema.cols.is_null() {
        // SAFETY: `schema.cols` has `n` valid `CColDef` entries.
        let cols = unsafe { slice::from_raw_parts(schema.cols, n) };
        for (i, d) in cols.iter().enumerate() {
            if col_def_label(d) == label {
                return Ok(i);
            }
        }
    }
    Err(err_msg(format!("the index has no leaf \"{label}\"")))
}

fn each_zone<F>(rel: *mut HostRel, label: &str, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(&CColDef, &CZone, u32),
{
    let schema = col_rel_schema(rel)?;
    let leaf = leaf_of(schema, label)?;
    // SAFETY: `leaf < schema.ncols` and `schema.cols` is valid.
    let col_def = unsafe { &*schema.cols.add(leaf) };
    for_each_part_rs(rel, |e, pd| {
        let part = part_open_rs(rel, pd.header_blk, pd.part_gen, e.part_id as u32)?;
        let Some(zs) = part_section_rs(part, SEC_ZONES) else {
            return Ok(());
        };
        // SAFETY: `part` is a valid opened `CSiftPart`.
        let ng = unsafe { (*part).hdr.ngranules };
        for g in 0..ng {
            let mut zbuf = [0u8; size_of::<CZone>()];
            let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * (size_of::<CZone>() as u64);
            part_read_sec_bytes_rs(rel, part, &zs, off, &mut zbuf)?;
            // SAFETY: `CZone` is POD and `zbuf` has exact size.
            let z = unsafe { ptr::read_unaligned(zbuf.as_ptr().cast::<CZone>()) };
            f(col_def, &z, g);
        }
        Ok(())
    })
}

fn eval_zone_verdict(
    fcinfo: *mut sift_abi::HostCallInfo,
    is_float: bool,
) -> Result<SqlRet, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut vals: [CColValue; 16] = zeroed();
        let nvals = if is_float {
            let (consts, _) = arg_array_copy::<f64>(fcinfo, 1)?;
            let n = consts.len().min(16);
            for (j, &fv) in consts.iter().take(n).enumerate() {
                vals[j].v_bits = fv.to_bits();
            }
            n
        } else {
            let (consts, _) = arg_array_copy::<i64>(fcinfo, 1)?;
            let n = consts.len().min(16);
            for (j, &iv) in consts.iter().take(n).enumerate() {
                vals[j].v_bits = iv as u64;
            }
            n
        };
        let mut pred: CColPred = zeroed();
        pred.op = arg_i32(fcinfo, 0)?;
        pred.nvals = nvals as c_int;
        pred.vals = vals.as_ptr();
        let mut z = CZone::default();
        if is_float {
            z.min = arg_f64(fcinfo, 2)?.to_bits() as i64;
            z.max = arg_f64(fcinfo, 3)?.to_bits() as i64;
        } else {
            z.min = arg_i64(fcinfo, 2)?;
            z.max = arg_i64(fcinfo, 3)?;
        }
        z.nnull = arg_i32(fcinfo, 4)? as u32;
        z.flags = arg_i32(fcinfo, 6)? as u32;
        let mut d: CColDef = zeroed();
        d.parent = -1;
        d.kind = F2T_COLK_SCALAR;
        d.store = if is_float { F2T_COLS_F8 } else { F2T_COLS_INT };
        d.r#type = if is_float {
            F2T_COLT_FLOAT8
        } else {
            F2T_COLT_INT8
        };
        d.path = c"".as_ptr();
        let nrows = arg_i32(fcinfo, 5)? as u32;
        let v = sift_f2_zone_verdict(
            (&raw const d).cast(),
            (&raw const pred).cast(),
            (&raw const z).cast(),
            nrows,
            false,
            ptr::null_mut(),
        );
        SqlRet::text(verdict_name(v))
    }
}

pub fn sql_zone_verdict_f8(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    eval_zone_verdict(fcinfo, true)
}

pub fn sql_zone_verdict_i8(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    eval_zone_verdict(fcinfo, false)
}

fn fmt_g(v: f64) -> String {
    if v.is_infinite() {
        return if v.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .to_owned();
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0".to_owned()
        } else {
            "0".to_owned()
        };
    }
    let abs = v.abs();
    if abs >= 1e-4 && abs < 1e6 {
        let s = format!("{v:.6}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if !trimmed.is_empty() && trimmed != "-" {
            return trimmed.to_owned();
        }
    }
    format!("{v}")
}

pub fn sql_zone_dump(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let label = arg_string(fcinfo, 1)?;
    let mut out = String::new();
    each_zone(rel.raw(), &label, |_d, z, g| {
        if !out.is_empty() {
            out.push(' ');
        }
        let flt = (z.flags & sift_abi::format::SIFT_ZONE_FLOAT) != 0;
        if flt {
            out.push_str(&format!(
                "{g}:{:x}:{}:{}:{}",
                z.flags & 0x7F,
                fmt_g(f64::from_bits(z.min as u64)),
                fmt_g(f64::from_bits(z.max as u64)),
                z.nnull
            ));
        } else {
            out.push_str(&format!(
                "{g}:{:x}:{}:{}:{}",
                z.flags & 0x7F,
                z.min,
                z.max,
                z.nnull
            ));
        }
    })?;
    SqlRet::text(&out)
}

pub fn sql_zone_census(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let rel = open_idx_share_nolock(fcinfo)?;
        let label = arg_string(fcinfo, 1)?;
        let op = arg_i32(fcinfo, 2)?;
        let (consts, _) = arg_array_copy::<f64>(fcinfo, 3)?;
        let nvals = consts.len().min(16);
        let mut vals: [CColValue; 16] = zeroed();
        for (j, &fv) in consts.iter().take(nvals).enumerate() {
            vals[j].v_bits = fv.to_bits();
        }
        let mut pred: CColPred = zeroed();
        pred.op = op;
        pred.nvals = nvals as c_int;
        pred.vals = vals.as_ptr();
        let mut counts = [0i32; 3];
        each_zone(rel.raw(), &label, |d, z, _g| {
            let v = sift_f2_zone_verdict(
                (&raw const *d).cast(),
                (&raw const pred).cast(),
                (&raw const *z).cast(),
                SIFT_GRANULE_ROWS as u32,
                false,
                ptr::null_mut(),
            );
            let slot = match v {
                ZoneVerdict::ZNone => 0,
                ZoneVerdict::ZMaybe => 1,
                ZoneVerdict::ZAll => 2,
            };
            counts[slot] += 1;
        })?;
        SqlRet::text(&format!("{}/{}/{}", counts[0], counts[1], counts[2]))
    }
}

/* ---- tid_offsets ---- */

pub fn sql_tid_offsets(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let rel = open_idx_share_nolock(fcinfo)?;
        let mut nparts = 0u64;
        let mut granules = 0u64;
        let mut exact = 0u64;
        for_each_part_rs(rel.raw(), |e, pd| {
            let part = part_open_desc_rs(rel.raw(), pd, e.part_id as u32)?;
            let (ng, ncols) = ((*part).hdr.ngranules, (*part).hdr.ncols as usize);
            let Some(gs) = part_section_rs(part, SEC_GRANULES) else {
                return Err(err_msg("missing SEC_GRANULES"));
            };
            let dir = part_granule_dir_rs(rel.raw(), part)?;
            let ends = part_tid_ends_rs(rel.raw(), part)?;
            let hdrlen = size_of::<CGranuleHeader>() + (ncols + 1) * size_of::<CChunkRef>();
            let mut hdr = vec![0u8; hdrlen];
            nparts += 1;
            granules += u64::from(ng);
            for g in 0..ng as usize {
                let (data_off, end_want) = ((*dir.add(g)).data_off, *ends.add(g));
                part_read_bytes_rs(rel.raw(), part, gs.off + data_off, &mut hdr)?;
                let c0 = ptr::read_unaligned(
                    hdr.as_ptr()
                        .add(size_of::<CGranuleHeader>())
                        .cast::<CChunkRef>(),
                );
                if c0.off.wrapping_add(c0.len) == end_want {
                    exact += 1;
                }
            }
            Ok(())
        })?;
        SqlRet::text(&format!("parts={nparts} granules={granules} exact={exact}"))
    }
}

pub fn sql_tid_hash_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let mut lookups = 0u64;
    let mut granules = 0u64;
    sift_rs_tid_hash_stats(reset, &mut lookups, &mut granules);
    SqlRet::text(&format!("{lookups} {granules}"))
}

/* ---- point_dir ---- */

use crate::host::fmix64 as pt_fmix64;

#[inline]
fn pt_hash_i64(v: i64) -> u64 {
    pt_fmix64(v as u64)
}

#[inline]
fn pt_hash_bytes(s: &[u8]) -> u64 {
    let mut h = pt_fmix64(s.len() as u64);
    let mut chunks = s.chunks_exact(8);
    for ch in &mut chunks {
        let mut b = [0u8; 8];
        b.copy_from_slice(ch);
        h = pt_fmix64(h ^ u64::from_ne_bytes(b));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut b = [0u8; 8];
        b[..rem.len()].copy_from_slice(rem);
        h = pt_fmix64(h ^ u64::from_ne_bytes(b));
    }
    h
}

#[inline]
fn pt_hash_combine(h: u64, x: u64) -> u64 {
    pt_fmix64(
        h ^ x
            .wrapping_add(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(h << 6)
            .wrapping_add(h >> 2),
    )
}

#[inline]
fn pt_bucket(h: u64, log2_buckets: u8) -> u32 {
    if log2_buckets == 0 {
        0
    } else {
        (h >> (64 - u32::from(log2_buckets))) as u32
    }
}

fn check_point_col(blob: &[u8], pc: &PointCol, cols: &[CSiftColIn], gstart: &[i32]) -> i32 {
    let nbuckets = 1usize << pc.log2_buckets;
    let start_off = pc.off_buckets as usize;
    let ref_off = pc.off_entries as usize;
    let read_u32 = |off: usize| -> u32 {
        let mut b = [0u8; 4];
        b.copy_from_slice(&blob[off..off + 4]);
        u32::from_ne_bytes(b)
    };
    let mut failures = 0i32;
    let mut nnz = 0i32;
    let ng = gstart.len() - 1;
    for g in 0..ng {
        for r in 0..(gstart[g + 1] - gstart[g]) {
            let row = (gstart[g] + r) as usize;
            let mut is_null = false;
            let mut h = 0u64;
            for i in 0..pc.nleaves as usize {
                let c = &cols[pc.leaves[i] as usize];
                // SAFETY: `c.isnull`, `c.i`, `c.s`, `c.slen` are valid for `row < n`.
                unsafe {
                    if !c.isnull.is_null() && *c.isnull.add(row) {
                        is_null = true;
                        break;
                    }
                    let x = if c.kind == SIFT_CELL_INT as i32 {
                        pt_hash_i64(*c.i.add(row))
                    } else {
                        let sp = *c.s.add(row);
                        let sl = *c.slen.add(row) as usize;
                        pt_hash_bytes(slice::from_raw_parts(sp.cast::<u8>(), sl))
                    };
                    h = if i == 0 { x } else { pt_hash_combine(h, x) };
                }
            }
            if is_null {
                continue;
            }
            nnz += 1;
            let want = ((g as u32) << F2T_POINT_ROW_BITS) | (r as u32);
            let b = pt_bucket(h, pc.log2_buckets as u8) as usize;
            let lo = read_u32(start_off + b * 4);
            let hi = read_u32(start_off + (b + 1) * 4);
            let mut found = false;
            for e in lo..hi {
                if read_u32(ref_off + (e as usize) * 4) == want {
                    found = true;
                    break;
                }
            }
            failures += i32::from(!found);
        }
    }
    failures += i32::from(pc.nentries as i32 != nnz);
    failures += i32::from(read_u32(start_off + nbuckets * 4) != pc.nentries);
    for b in 0..nbuckets {
        let lo = read_u32(start_off + b * 4);
        let hi = read_u32(start_off + (b + 1) * 4);
        for e in lo.saturating_add(1)..hi {
            let prev = read_u32(ref_off + ((e - 1) as usize) * 4);
            let cur = read_u32(ref_off + (e as usize) * 4);
            failures += i32::from(prev >= cur);
        }
    }
    failures
}

fn call_point_dir_build(
    rows: &CF2tRows,
    gstart: &[i32],
    part_bytes: u64,
    out: &mut CStringInfoData,
) -> Result<bool, SiftError> {
    out.len = 0;
    let mut built = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_point_dir_build` returns `SiftStatus`.
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_point_dir_build(
                (&raw const *rows).cast(),
                gstart.as_ptr(),
                (gstart.len() - 1) as c_int,
                part_bytes,
                (&raw mut *out).cast(),
                &mut built,
            )
        })
    };
    check_st(st, &eb)?;
    Ok(built)
}

pub fn sql_s55_point_dir(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let n = arg_i32(fcinfo, 0)?;
        if n < F2T_POINT_MIN_ROWS {
            return Err(err_param(format!(
                "rows must be at least {F2T_POINT_MIN_ROWS}"
            )));
        }
        let nu = n as usize;
        let mut rs = arg_i32(fcinfo, 1)? as i64 as u64;
        const UNIQUE: usize = 0;
        const WIDE: usize = 1;
        const NARROW: usize = 2;
        const TIMELIKE: usize = 3;
        const TAGGED: usize = 4;
        const NULLY: usize = 5;
        const TEXTKEY: usize = 6;
        const UUIDKEY: usize = 7;
        const PAIR_A: usize = 8;
        const PAIR_B: usize = 9;
        const ZONE_TEST_COLUMNS: usize = 10;

        let mut vals: Vec<Vec<i64>> = (0..ZONE_TEST_COLUMNS).map(|_| vec![0i64; nu]).collect();
        let mut nulls = vec![false; nu];
        let none = vec![false; nu];
        let mut tags = vec![0u8; nu];
        let mut text_buf = vec![[0u8; 16]; nu];
        let mut uuid_buf = vec![[0u8; 16]; nu];
        let mut textlen = vec![11u32; nu];
        let mut uuidlen = vec![16u32; nu];
        for r in 0..nu {
            let x = splitmix_next(&mut rs);
            let ri = r as i64;
            vals[UNIQUE][r] = ri * 7919 + 13;
            vals[WIDE][r] = ((x >> 20) % ((nu as u64) / 2 + 1)) as i64;
            vals[NARROW][r] = ((x >> 20) % 9) as i64;
            vals[TIMELIKE][r] = ri * 1000;
            vals[TAGGED][r] = ri;
            vals[NULLY][r] = ((x >> 24) % ((nu as u64) / 2 + 1)) as i64;
            vals[PAIR_A][r] = (r % 211) as i64;
            vals[PAIR_B][r] = (r / 211) as i64;
            nulls[r] = r % 3 == 0;
            tags[r] = u8::from(r == nu - 1);
            let s = format!("k{:010}", ((x >> 20) % (nu as u64)) as i32);
            let sb = s.as_bytes();
            text_buf[r][..sb.len()].copy_from_slice(sb);
            textlen[r] = sb.len() as u32;
            uuid_buf[r][..8].copy_from_slice(&x.to_ne_bytes());
            uuid_buf[r][8..12].copy_from_slice(&(r as i32).to_ne_bytes());
            uuid_buf[r][12..16].fill(0x5A);
            uuidlen[r] = 16;
        }
        let textp: Vec<*const c_char> = text_buf.iter().map(|b| b.as_ptr().cast()).collect();
        let uuidp: Vec<*const c_char> = uuid_buf.iter().map(|b| b.as_ptr().cast()).collect();

        let mut cols: [CSiftColIn; ZONE_TEST_COLUMNS] = zeroed();
        for c in 0..ZONE_TEST_COLUMNS {
            cols[c].kind = SIFT_CELL_INT as i32;
            cols[c].i = vals[c].as_ptr();
            cols[c].isnull = if c == NULLY {
                nulls.as_ptr()
            } else {
                none.as_ptr()
            };
            cols[c].tag = if c == TAGGED {
                tags.as_ptr()
            } else {
                ptr::null()
            };
        }
        cols[TEXTKEY].kind = SIFT_CELL_STR as i32;
        cols[TEXTKEY].s = textp.as_ptr();
        cols[TEXTKEY].slen = textlen.as_ptr();
        cols[TEXTKEY].isnull = none.as_ptr();
        cols[UUIDKEY].kind = SIFT_CELL_STR as i32;
        cols[UUIDKEY].hint = SIFT_CHINT_UUID;
        cols[UUIDKEY].s = uuidp.as_ptr();
        cols[UUIDKEY].slen = uuidlen.as_ptr();
        cols[UUIDKEY].isnull = none.as_ptr();

        let mut gstart = Vec::with_capacity(nu / SIFT_GRANULE_ROWS + 2);
        let mut from = 0i32;
        while from < n {
            gstart.push(from);
            from += SIFT_GRANULE_ROWS as i32;
        }
        gstart.push(n);

        let sort_cols = [UNIQUE as u16];
        let mut rows: CF2tRows = zeroed();
        rows.nrows = n;
        rows.ncols = ZONE_TEST_COLUMNS as c_int;
        rows.cols = cols.as_ptr();
        rows.time_col = (1 + TIMELIKE) as c_int;
        rows.sort_cols = sort_cols.as_ptr();
        rows.nsort = 1;

        let mut out = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        let mut eb = SiftErrBuf::zeroed();
        check_st(sift_f2d_gran_sb_init(&mut out, &mut eb), &eb)?;
        let mut failures = 0i32;
        failures += i32::from(!call_point_dir_build(
            &rows,
            &gstart,
            (nu as u64) * 1000,
            &mut out,
        )?);
        let blob = slice::from_raw_parts(out.data.cast::<u8>(), out.len as usize);
        let hdr = ptr::read_unaligned(blob.as_ptr().cast::<PointHdr>());
        failures += i32::from(!(hdr.magic == F2T_POINT_MAGIC && hdr.version == F2T_POINT_VERSION));
        let mut composite = 0i32;
        let mut pairs = 0i32;
        for k in 0..hdr.ncols as usize {
            let off = size_of::<PointHdr>() + k * size_of::<PointCol>();
            let pc = ptr::read_unaligned(blob.as_ptr().add(off).cast::<PointCol>());
            for i in 0..pc.nleaves as usize {
                let lv = pc.leaves[i] as usize;
                failures += i32::from(
                    !(lv != TIMELIKE
                        && lv != TAGGED
                        && (lv != NARROW || pc.nleaves > 1)
                        && lv != UNIQUE),
                );
            }
            for i in pc.nleaves as usize..F2T_POINT_MAX_COMP {
                failures += i32::from(pc.leaves[i] != F2T_POINT_NO_LEAF);
            }
            let want_kind = if pc.nleaves > 1 {
                F2T_PK_COMPOSITE
            } else if pc.leaves[0] as usize == UUIDKEY {
                F2T_PK_UUID16
            } else if pc.leaves[0] as usize == TEXTKEY {
                F2T_PK_TEXT
            } else {
                F2T_PK_INT64
            };
            failures += i32::from(pc.key_kind != want_kind);
            let pair = pc.nleaves == 2
                && (pc.leaves[0] as usize + pc.leaves[1] as usize) == (PAIR_A + PAIR_B);
            failures += i32::from(
                ((pc.flags & u16::from(F2T_PCOL_UNIQUE)) != 0)
                    != (pc.leaves[0] as usize == UUIDKEY || pair),
            );
            composite += i32::from(pc.key_kind == F2T_PK_COMPOSITE);
            pairs += i32::from(pair);
            failures += check_point_col(blob, &pc, &cols, &gstart);
        }
        failures +=
            i32::from(!(pairs == 1 && composite >= 1 && i32::from(hdr.ncols) == 4 + composite));
        let nkeys = hdr.ncols;

        rows.nsort = 0;
        failures += i32::from(!call_point_dir_build(
            &rows,
            &gstart,
            (nu as u64) * 1000,
            &mut out,
        )?);
        let hdr2 = ptr::read_unaligned(out.data.cast::<PointHdr>());
        failures += i32::from(hdr2.ncols != nkeys + 1);
        failures += i32::from(!call_point_dir_build(
            &rows,
            &gstart,
            (nu as u64) * 40,
            &mut out,
        )?);
        let hdr3 = ptr::read_unaligned(out.data.cast::<PointHdr>());
        failures += i32::from(hdr3.ncols != 2);
        failures += i32::from(call_point_dir_build(
            &rows,
            &gstart,
            (nu as u64) * 8,
            &mut out,
        )?);
        rows.ncol_ids = 1;
        failures += i32::from(!call_point_dir_build(
            &rows,
            &gstart,
            (nu as u64) * 1000,
            &mut out,
        )?);
        rows.ncol_ids = 0;
        rows.nrows = F2T_POINT_MIN_ROWS - 1;
        failures += i32::from(call_point_dir_build(
            &rows,
            &gstart,
            (nu as u64) * 1000,
            &mut out,
        )?);
        if !out.data.is_null() {
            pg_free(out.data);
        }
        let _ = offset_of!(PointHdr, ncols);
        Ok(SqlRet::i32(failures))
    }
}

pub fn sql_point_keys(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let schema = col_rel_schema(rel.raw())?;
    let cx = pg_xact_ctx(0)?.cur_cx;
    let mut out = String::new();
    for_each_part_rs(rel.raw(), |e, pd| {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the enclosing checks.
        unsafe {
            let part = part_open_rs(rel.raw(), pd.header_blk, pd.part_gen, e.part_id as u32)?;
            let mut dir = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            let st = crate::guard::run_ffi(&mut eb, || {
                sift_rs_point_dir_open(rel.raw(), part, cx, &mut dir)
            });
            check_st(st, &eb)?;
            if !out.is_empty() {
                out.push_str(" | ");
            }
            if dir.is_null() {
                out.push('-');
                return Ok(());
            }
            let pcs = {
                let dr = &*dir;
                &dr.cols[..dr.hdr.ncols as usize]
            };
            for (c, pc) in pcs.iter().enumerate() {
                if c > 0 {
                    out.push(' ');
                }
                out.push_str(&format!("{}:", pc.key_kind));
                for l in 0..pc.nleaves as usize {
                    if l > 0 {
                        out.push('+');
                    }
                    let def = &*schema.cols.add(pc.leaves[l] as usize);
                    out.push_str(&col_def_label(def));
                }
                out.push_str(&format!(
                    ":{}:{}",
                    i32::from((pc.flags & u16::from(F2T_PCOL_UNIQUE)) != 0),
                    pc.nentries
                ));
            }
            Ok(())
        }
    })?;
    SqlRet::text(&out)
}
