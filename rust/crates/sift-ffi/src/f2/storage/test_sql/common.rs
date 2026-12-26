//! Shared test-only helpers and `col/f2/test_int.h` C-ABI exports.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftFsmStats;
use crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_check;
use crate::f2c_preagg_derived_ffi::preagg_decl::SiftPreaggDecl;
use crate::f2d_storage_ffi::abi::{
    CColDef, CExtent, CGranuleDesc, CPartDesc, CPendDelRec, CSecDirEntry, SIFT_CELL_INT,
    SIFT_CELL_STR, pg_free, sift_f2d_part_read_sec_bytes_try, sift_f2d_part_read_sec_try,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_ffi::sift_rs_f2_pending_dead;
use crate::f2d_storage_ffi::granule_abi::{
    CChunkRef, CGranuleHeader, CGranulePartDict, CGranuleView, CPartDicts,
};
use crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_open_part;
use crate::f2d_storage_ffi::pg_prims::{
    PG_EXCLUSIVE_LOCK, SIFT_PART_CHANGE, mf_read_parts, mf_read_range,
};
use crate::f2d_storage_ffi::test_sql::host::{
    F2T_FROZEN_XID, F2tCall, LOCK_ACCESS_SHARE, RelGuard, arg_i64, arg_opt_i64, check_st, d_i64,
    err_msg, host_call, pg_xact_ctx, rel_info,
};
use crate::r3_core_ffi::part_lock::sift_part_lock_mode_held;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::{
    sift_r3_part_open, sift_r3_part_open_desc, sift_r3_part_write,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{
    sift_r3_part_blocks, sift_r3_part_read_bytes, sift_r3_part_read_phys_bytes,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::{
    sift_r3_part_dict_load, sift_r3_part_dicts, sift_r3_part_granule_dir,
    sift_r3_part_read_granule_cols, sift_r3_part_tid_ends,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_tids::sift_r3_part_read_tids;
use crate::r3_f2_gp_ffi::granule_part_ffi::write::sift_r3_part_write_rows;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CPartIn;

pub use crate::f2::storage::abi::consts::F2_NCOLS;
pub use crate::f2::storage::abi::consts::F2T_PART_COMPACT;
pub use crate::f2::storage::abi::consts::F2T_SPLIT_LOCK_BLKNO;

static F2_KINDS: [i32; F2_NCOLS] = [
    SIFT_CELL_INT as i32,
    SIFT_CELL_STR as i32,
    SIFT_CELL_INT as i32,
    SIFT_CELL_INT as i32,
];
static F2_SORT: [u16; 1] = [0];
static F2_DECL: SiftPreaggDecl = SiftPreaggDecl {
    ndims: 1,
    dim: [3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    nmeas: 1,
    meas: [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    ndist: 0,
    dist: [0; 8],
    nrdims: 0,
    rdim: [0; 16],
    nrmeas: 0,
    rmeas: [0; 16],
    nbuckets: 0,
    bleaf: [0; 16],
    bcut: [[0.0; 2]; 16],
};

const ENC_NAMES: [&str; 27] = [
    "?",
    "TID_DELTA",
    "INT_FOR",
    "INT_DELTA",
    "INT_CONST",
    "DICT_CODE",
    "STR_INLINE",
    "FLOAT_RAW",
    "LIST_LEN",
    "ALL_NULL",
    "BOOL_BITS",
    "NUM64",
    "NUM128",
    "UUID16",
    "INTERVAL16",
    "RLE",
    "ALP",
    "SCALE",
    "STR_VIEW",
    "TID_BLOCK",
    "FLOAT_BSS",
    "STR_FSST",
    "STR_BLOCK",
    "FIXED16",
    "KEY_PRESENT",
    "ALP_RD",
    "STR_PROMO",
];

/// Canonical encoding names indexed by `enc & SIFT_ENC_MASK`.
pub fn enc_label(enc: u16) -> &'static str {
    let idx = (enc & 0xFF) as usize;
    ENC_NAMES.get(idx).copied().unwrap_or("?")
}

#[inline]
pub fn splitmix_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline]
pub fn lcg_rnd(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 17
}

/// Encodes signed `i64` into the 40-byte big-endian order-preserving bound key.
pub fn encode_key(v: i64) -> [u8; SIFT_BOUND_BYTES] {
    let mut out = [0u8; SIFT_BOUND_BYTES];
    let u = (v as u64) ^ (1u64 << 63);
    out[0] = 1;
    out[1..9].copy_from_slice(&u.to_be_bytes());
    out
}

/// Decodes a 40-byte bound key back to `Some(i64)` (or `None` if zero/unbounded).
pub fn decode_key(k: &[u8]) -> Option<i64> {
    if k.len() < 9 || k[0] == 0 {
        return None;
    }
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&k[1..9]);
    let u = u64::from_be_bytes(bytes);
    Some((u ^ (1u64 << 63)) as i64)
}

/// Converts a bound key to `(datum, is_null)` for SQL output.
pub fn bound_datum(k: &[u8]) -> (u64, bool) {
    match decode_key(k) {
        Some(v) => (d_i64(v), false),
        None => (d_i64(0), true),
    }
}

/// Reads an optional bigint bound argument (`NULL` -> all-zero bound).
pub fn arg_bound_rs(fcinfo: *mut c_void, idx: i32) -> Result<[u8; SIFT_BOUND_BYTES], SiftError> {
    Ok(match arg_opt_i64(fcinfo, idx)? {
        Some(v) => encode_key(v),
        None => [0u8; SIFT_BOUND_BYTES],
    })
}

/// Constructs the synthetic 4-column test `SiftPartSpec`.
pub fn make_test_spec(preagg: bool) -> CSiftPartSpec {
    // SAFETY: `CSiftPartSpec` is a C POD struct.
    let mut spec: CSiftPartSpec = unsafe { zeroed() };
    spec.ncols = F2_NCOLS as c_int;
    spec.kinds = F2_KINDS.as_ptr();
    spec.nsort = 1;
    spec.sort_cols = F2_SORT.as_ptr();
    spec.preagg = preagg;
    spec.preagg_decl = (&raw const F2_DECL).cast();
    spec
}

#[inline]
pub fn make_tid(base: i64, i: i32) -> u64 {
    (((base + i64::from(i / 100)) as u64) << 16) | ((i % 100 + 1) as u64)
}

/// Deterministic test row generator matching `f2t_gen_row`.
pub fn gen_row(mode: i32, k: i64) -> (i64, bool, i64, bool, String, bool) {
    let mut m = ((k.wrapping_mul(7)) % 100 + 100) % 100;
    let mut d = ((k % 5) + 5) % 5;
    let mut mnull = false;
    let dnull = false;
    let mut snull = false;
    let s = format!("row{k}");
    if mode == 1 {
        mnull = true;
        d = 3;
    } else if mode == 2 {
        mnull = k % 3 == 0;
        snull = k % 7 == 0;
    } else if mode == 3 {
        snull = k % 61 != 0;
    }
    let _ = &mut m;
    (m, mnull, d, dnull, s, snull)
}

pub fn xmin_of_rs(arg: i64) -> Result<u32, SiftError> {
    if arg == 0 {
        return Ok(F2T_FROZEN_XID);
    }
    if arg < 0 {
        return Ok(pg_xact_ctx(1)?.cur_xid);
    }
    Ok(arg as u32)
}

pub fn col_meta_read(rel: *mut c_void) -> Result<SiftColMetaPageData, SiftError> {
    // SAFETY: `SiftColMetaPageData` is a C POD struct.
    let mut meta: SiftColMetaPageData = unsafe { zeroed() };
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.p[1] = (&raw mut meta).cast();
    host_call(40, &mut c)?;
    Ok(meta)
}

pub fn manifest_new_gen(rel: *mut c_void, count: u64) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.u[0] = count;
    host_call(43, &mut c)?;
    Ok(c.u[0])
}

pub fn manifest_check(rel: *mut c_void) -> Result<u64, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    host_call(46, &mut c)?;
    Ok(c.u[0])
}

pub fn fsm_check_rs(rel: *mut c_void) -> Result<CSiftFsmStats, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    host_call(79, &mut c)?;
    let info = rel_info(rel, false)?;
    // SAFETY: `CSiftFsmStats` is a POD struct.
    let mut out: CSiftFsmStats = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `rel` is an open relation; `sift_rs_fsm_check` returns `SiftStatus`.
    let st = unsafe {
        sift_rs_fsm_check(
            rel.cast(),
            info.relkind == crate::f2d_storage_ffi::test_sql::host::RELKIND_INDEX_BYTE,
            &mut out,
            &mut eb,
        )
    };
    check_st(st, &eb)?;
    Ok(out)
}

pub fn check_compact_locks_rs(rel: *mut c_void, part_id: u64) -> Result<(), SiftError> {
    let info = rel_info(rel, false)?;
    let mut c = F2tCall::default();
    c.i[0] = 2;
    c.u[0] = u64::from(info.lock_db_id);
    c.u[1] = u64::from(info.lock_rel_id);
    c.u[2] = u64::from(F2T_SPLIT_LOCK_BLKNO);
    host_call(28, &mut c)?;
    // SAFETY: `sift_part_lock_mode_held` is non-throwing Rust.
    let held_compact = unsafe {
        sift_part_lock_mode_held(rel, part_id as u32, F2T_PART_COMPACT, PG_EXCLUSIVE_LOCK)
    };
    // SAFETY: `sift_part_lock_mode_held` is non-throwing Rust.
    let held_change = unsafe {
        sift_part_lock_mode_held(rel, part_id as u32, SIFT_PART_CHANGE, PG_EXCLUSIVE_LOCK)
    };
    if c.b[0] || held_compact || held_change {
        return Err(err_msg("compaction left a heavyweight lock held"));
    }
    Ok(())
}

/// Finds partition `(idarg, loarg)` and returns `(entry, parts_vec)`.
pub fn find_parts_rs(
    rel: *mut c_void,
    fcinfo: *mut c_void,
    idarg: i32,
    loarg: i32,
) -> Result<(CSiftPartitionEntry, Vec<CSiftPartDesc>), SiftError> {
    let part_id = arg_i64(fcinfo, idarg)?;
    let lo = arg_bound_rs(fcinfo, loarg)?;
    // SAFETY: `rel` is a valid open relation.
    let mr = unsafe { mf_read_range(rel, lo.as_ptr(), ptr::null()) }?;
    if mr.n == 0 || mr.entries.is_null() {
        if !mr.entries.is_null() {
            // SAFETY: `mr.entries` was palloc'd by `sift_manifest_read_range`.
            unsafe { pg_free(mr.entries.cast()) };
        }
        return Err(err_msg(format!(
            "partition {part_id} is not in the manifest"
        )));
    }
    // SAFETY: `mr.n > 0` and `mr.entries` is valid.
    let entry = unsafe { *mr.entries };
    // SAFETY: free manifest read buffer after copying first entry.
    unsafe { pg_free(mr.entries.cast()) };
    if entry.part_id != part_id as u64 {
        return Err(err_msg(format!(
            "partition {part_id} is not in the manifest"
        )));
    }
    let parts = read_parts_vec(rel, &entry)?;
    Ok((entry, parts))
}

/// Reads all part descriptors for `entry` into a Rust `Vec<CSiftPartDesc>` (freeing C array).
pub fn read_parts_vec(
    rel: *mut c_void,
    entry: &CSiftPartitionEntry,
) -> Result<Vec<CSiftPartDesc>, SiftError> {
    // SAFETY: `rel` and `entry` are valid.
    let (ptr, np) = unsafe { mf_read_parts(rel, entry) }?;
    let out = if np > 0 && !ptr.is_null() {
        // SAFETY: `mf_read_parts` returned `np` contiguous `CSiftPartDesc` entries (312 bytes).
        unsafe { slice::from_raw_parts(ptr.cast::<CSiftPartDesc>(), np as usize) }.to_vec()
    } else {
        Vec::new()
    };
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated by `sift_manifest_read_parts`.
        unsafe { pg_free(ptr.cast()) };
    }
    Ok(out)
}

/// Reads all manifest partition entries into a Rust `Vec` (returns `(version, entries)`).
pub fn read_all_partitions(rel: *mut c_void) -> Result<(u64, Vec<CSiftPartitionEntry>), SiftError> {
    // SAFETY: `rel` is valid; null bounds request full manifest range.
    let mr = unsafe { mf_read_range(rel, ptr::null(), ptr::null()) }?;
    let entries = if mr.n > 0 && !mr.entries.is_null() {
        // SAFETY: `mr.entries` has `mr.n` valid entries.
        unsafe { slice::from_raw_parts(mr.entries, mr.n as usize) }.to_vec()
    } else {
        Vec::new()
    };
    if !mr.entries.is_null() {
        // SAFETY: `mr.entries` was allocated by `sift_manifest_read_range`.
        unsafe { pg_free(mr.entries.cast()) };
    }
    Ok((mr.version, entries))
}

/// Finds generation `pgen` in `parts` or returns an error.
pub fn find_gen_rs(parts: &[CSiftPartDesc], pgen: u64) -> Result<CSiftPartDesc, SiftError> {
    parts
        .iter()
        .copied()
        .find(|p| p.part_gen == pgen)
        .ok_or_else(|| err_msg(format!("no part of generation {pgen}")))
}

/// Iterates every `(partition_entry, part_desc)` in manifest order.
pub fn for_each_part_rs<F>(rel: *mut c_void, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(&CSiftPartitionEntry, &CSiftPartDesc) -> Result<(), SiftError>,
{
    let (_, entries) = read_all_partitions(rel)?;
    for e in &entries {
        let parts = read_parts_vec(rel, e)?;
        for pd in &parts {
            f(e, pd)?;
        }
    }
    Ok(())
}

pub fn part_open_rs(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_open` returns `SiftStatus` without longjmp.
    let st = unsafe { sift_r3_part_open(rel, header_blk, part_gen, part_id, &mut out, &mut eb) };
    check_st(st, &eb)?;
    Ok(out.cast::<CSiftPart>())
}

pub fn part_open_desc_rs(
    rel: *mut c_void,
    pd: &CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `CSiftPartDesc` and `CPartDesc` have identical 312-byte C layout.
    let st = unsafe {
        sift_r3_part_open_desc(
            rel,
            (&raw const *pd).cast::<CPartDesc>(),
            part_id,
            &mut out,
            &mut eb,
        )
    };
    check_st(st, &eb)?;
    Ok(out.cast::<CSiftPart>())
}

pub fn part_section_rs(part: *const CSiftPart, tag: u16) -> Option<CSecDirEntry> {
    if part.is_null() {
        return None;
    }
    // SAFETY: `part` is a valid opened `CSiftPart` with `hdr.nsec` entries in `secdir`.
    let (nsec, secdir) = unsafe { ((*part).hdr.nsec as usize, (*part).secdir) };
    if nsec == 0 || secdir.is_null() {
        return None;
    }
    // SAFETY: `secdir` has `nsec` valid `CSecDirEntry` elements.
    let secs = unsafe { slice::from_raw_parts(secdir, nsec) };
    secs.iter().copied().find(|s| s.tag == tag)
}

pub fn part_granule_dir_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> Result<*mut CGranuleDesc, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_granule_dir` returns `SiftStatus`.
    let st = unsafe { sift_r3_part_granule_dir(rel, part.cast(), &mut out, &mut eb) };
    check_st(st, &eb)?;
    Ok(out)
}

pub fn part_tid_ends_rs(rel: *mut c_void, part: *const CSiftPart) -> Result<*const u32, SiftError> {
    let mut out = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_tid_ends` returns `SiftStatus`.
    let st = unsafe { sift_r3_part_tid_ends(rel, part.cast(), &mut out, &mut eb) };
    check_st(st, &eb)?;
    Ok(out)
}

fn part_read_raw_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    off: u64,
    dst: &mut [u8],
    phys: bool,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let f = if phys {
        sift_r3_part_read_phys_bytes
    } else {
        sift_r3_part_read_bytes
    };
    // SAFETY: `dst` is writable for `dst.len()` bytes.
    let st = unsafe {
        f(
            rel,
            part.cast(),
            off,
            dst.len() as u64,
            dst.as_mut_ptr().cast(),
            &mut eb,
        )
    };
    check_st(st, &eb)
}

pub fn part_read_bytes_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    part_read_raw_rs(rel, part, off, dst, false)
}

pub fn part_read_phys_bytes_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    phys_off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    part_read_raw_rs(rel, part, phys_off, dst, true)
}

pub fn part_read_sec_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    tag: u16,
) -> Result<Option<(*mut u8, u64)>, SiftError> {
    let mut ptr_out: *mut c_void = ptr::null_mut();
    let mut len_out = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2d_part_read_sec_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2d_part_read_sec_try(rel, part.cast(), tag, &mut len_out, &mut ptr_out, &mut eb)
    };
    check_st(st, &eb)?;
    if ptr_out.is_null() {
        Ok(None)
    } else {
        Ok(Some((ptr_out.cast::<u8>(), len_out)))
    }
}

pub fn part_read_sec_bytes_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: &CSecDirEntry,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2d_part_read_sec_bytes_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2d_part_read_sec_bytes_try(
            rel,
            part.cast(),
            sec,
            off,
            dst.len() as u64,
            dst.as_mut_ptr().cast(),
            &mut eb,
        )
    };
    check_st(st, &eb)
}

pub fn part_read_granule_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
) -> Result<(*mut c_char, CGranuleDesc), SiftError> {
    let mut gd = CGranuleDesc::default();
    let mut rec = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_read_granule_cols` with `want = null` reads the full granule.
    let st = unsafe {
        sift_r3_part_read_granule_cols(rel, part.cast(), g, ptr::null(), &mut gd, &mut rec, &mut eb)
    };
    check_st(st, &eb)?;
    Ok((rec, gd))
}

pub fn part_read_tids_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
) -> Result<*mut u64, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_read_tids` returns `SiftStatus`.
    let st = unsafe { sift_r3_part_read_tids(rel, part.cast(), dir, g, &mut out, &mut eb) };
    check_st(st, &eb)?;
    Ok(out)
}

pub fn part_blocks_rs(part: *const CSiftPart) -> Result<Vec<CExtent>, SiftError> {
    let mut n: c_int = 0;
    let mut ptr_out: *mut CExtent = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_blocks` returns `SiftStatus`.
    let st = unsafe { sift_r3_part_blocks(part.cast(), &mut n, &mut ptr_out, &mut eb) };
    check_st(st, &eb)?;
    let out = if n > 0 && !ptr_out.is_null() {
        // SAFETY: `ptr_out` has `n` valid `CExtent` entries.
        unsafe { slice::from_raw_parts(ptr_out, n as usize) }.to_vec()
    } else {
        Vec::new()
    };
    if !ptr_out.is_null() {
        // SAFETY: `ptr_out` was palloc'd by `sift_r3_part_blocks`.
        unsafe { pg_free(ptr_out.cast()) };
    }
    Ok(out)
}

pub fn part_write_rs(rel: *mut c_void, input: &CPartIn) -> Result<CSiftPartDesc, SiftError> {
    // SAFETY: `CSiftPartDesc` is a 312-byte C POD struct matching `CPartDesc`.
    let mut out: CSiftPartDesc = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_write` returns `SiftStatus`.
    let st = unsafe { sift_r3_part_write(rel, input, (&raw mut out).cast::<CPartDesc>(), &mut eb) };
    check_st(st, &eb)?;
    Ok(out)
}

pub fn part_write_rows_rs(
    rel: *mut c_void,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: i32,
    rows: *const c_void,
) -> Result<CSiftPartDesc, SiftError> {
    // SAFETY: `CSiftPartDesc` is a 312-byte C POD struct matching `CPartDesc`.
    let mut out: CSiftPartDesc = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_write_rows` returns `SiftStatus`.
    let st = unsafe {
        sift_r3_part_write_rows(
            rel,
            part_id,
            part_gen,
            level,
            tier,
            rows,
            ptr::null_mut(),
            (&raw mut out).cast::<CPartDesc>(),
            &mut eb,
        )
    };
    check_st(st, &eb)?;
    Ok(out)
}

pub fn part_dicts_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> Result<*const CPartDicts, SiftError> {
    let mut out = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_dicts` returns `SiftStatus`.
    let st = unsafe { sift_r3_part_dicts(rel, part.cast(), &mut out, &mut eb) };
    check_st(st, &eb)?;
    Ok(out.cast::<CPartDicts>())
}

pub fn part_dict_load_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    col: i32,
    kind: u16,
) -> Result<*const CGranulePartDict, SiftError> {
    let mut out = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_part_dict_load` returns `SiftStatus`.
    let st = unsafe { sift_r3_part_dict_load(rel, part.cast(), col, kind, &mut out, &mut eb) };
    check_st(st, &eb)?;
    Ok(out.cast::<CGranulePartDict>())
}

pub fn dir_rows_vec(rel: *mut c_void, part: *const CSiftPart) -> Result<Vec<u16>, SiftError> {
    let dir = part_granule_dir_rs(rel, part)?;
    // SAFETY: `part` is a valid opened `CSiftPart`.
    let ng = unsafe { (*part).hdr.ngranules as usize };
    if ng == 0 || dir.is_null() {
        return Ok(vec![0u16]);
    }
    // SAFETY: `dir` has `ng` valid `CGranuleDesc` entries.
    let ds = unsafe { slice::from_raw_parts(dir, ng) };
    Ok(ds.iter().map(|g| g.nrows).collect())
}

/// Returns the human-readable leaf label (`path` if non-empty, else `name`).
pub fn col_def_label(d: &CColDef) -> String {
    let ptr = if !d.path.is_null() {
        // SAFETY: `d.path` is NUL-terminated.
        let cs = unsafe { core::ffi::CStr::from_ptr(d.path) };
        if !cs.to_bytes().is_empty() {
            d.path
        } else {
            d.name
        }
    } else {
        d.name
    };
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: `ptr` is a valid NUL-terminated C string in `SiftColDef`.
    unsafe { core::ffi::CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

pub fn col_def_has_path(d: &CColDef) -> bool {
    if d.path.is_null() {
        return false;
    }
    // SAFETY: `d.path` is a NUL-terminated C string.
    !unsafe { core::ffi::CStr::from_ptr(d.path) }
        .to_bytes()
        .is_empty()
}

/// Reads `l0_head` of a partition entry via `sift_part_tail_read`.
pub fn part_l0_head_rs(rel: *mut c_void, entry: &CSiftPartitionEntry) -> Result<u32, SiftError> {
    let tv = part_tail_read_rs(rel, entry, None)?;
    Ok(tv.l0_head)
}

/// Reads `pd_head` of a partition entry via `sift_part_tail_read`.
pub fn part_pd_head_rs(rel: *mut c_void, entry: &CSiftPartitionEntry) -> Result<u32, SiftError> {
    let tv = part_tail_read_rs(rel, entry, None)?;
    Ok(tv.pd_head)
}

/// C-ABI prefix of `SiftPartTailView` (`src/core/f2/manifest/tail.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2tPartTailView {
    pub tail_blk: u32,
    pub _pad0: u32,
    pub tail_gen: u64,
    pub tail_seq: u64,
    pub tail_ver: u16,
    pub _pad1: u16,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub _pad2: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub _rest: [u8; 256],
}

pub fn part_tail_read_rs(
    rel: *mut c_void,
    entry: &CSiftPartitionEntry,
    ver: Option<u64>,
) -> Result<CF2tPartTailView, SiftError> {
    // SAFETY: POD struct with generous trailing scratch buffer for `SiftPartTailView`.
    let mut tv: CF2tPartTailView = unsafe { zeroed() };
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.p[1] = (&raw const *entry).cast_mut().cast();
    c.p[2] = (&raw mut tv).cast();
    if let Some(v) = ver {
        c.b[0] = true;
        c.u[0] = v;
    }
    host_call(83, &mut c)?;
    Ok(tv)
}

pub const F2T_PARTENTRY_TAIL_BACKED: u32 = 1 << 8;

#[inline]
pub fn partentry_is_tail_backed(e: &CSiftPartitionEntry) -> bool {
    (e.flags & F2T_PARTENTRY_TAIL_BACKED) != 0
}

#[inline]
pub fn partentry_disk_tail_blk(e: &CSiftPartitionEntry) -> u32 {
    if partentry_is_tail_backed(e) {
        e.pend_del_blk
    } else {
        INVALID_BLOCK_NUMBER
    }
}

/// Commits a manifest edit via `f2_test_pg.c` `op == 45` (constructing `SiftManifestEdit` in C).
#[allow(clippy::too_many_arguments)]
pub fn manifest_commit_rs(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    drop_gens: *const u64,
    ndrop: i32,
    add_parts: *const CSiftPartDesc,
    nadd: i32,
    key_sig: u32,
    release: *const CExtent,
    nrelease: i32,
    update_scopes: *const c_void,
    nupdate_scopes: i32,
) -> Result<u64, SiftError> {
    let mut c = F2tCall {
        p: [
            rel,
            key_lo.cast_mut().cast(),
            drop_gens.cast_mut().cast(),
            add_parts.cast_mut().cast(),
            release.cast_mut().cast(),
            update_scopes.cast_mut(),
        ],
        u: [part_id, u64::from(key_sig), 0, 0, 0, 0],
        i: [
            i64::from(ndrop),
            i64::from(nadd),
            i64::from(nrelease),
            i64::from(nupdate_scopes),
            0,
            0,
        ],
        ..F2tCall::default()
    };
    host_call(45, &mut c)?;
    Ok(c.u[0])
}

/// Reads granule `g` of `part` and opens its `CGranuleView`; returns `(rec, gd, view)`.
/// Caller must free `rec` via `pg_free` when done.
pub fn open_part_granule_rs(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
) -> Result<(*mut c_char, CGranuleDesc, CGranuleView), SiftError> {
    let (rec, gd) = part_read_granule_rs(rel, part, g)?;
    // SAFETY: `CGranuleView` is POD.
    let mut v: CGranuleView = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_granule_open_part` returns `SiftStatus`.
    let st = unsafe {
        sift_rs_granule_open_part(rel, part.cast(), rec, gd.data_len, &gd, &mut v, &mut eb)
    };
    if st != sift_abi::SiftStatus::Ok {
        // SAFETY: free `rec` before propagating error.
        unsafe { pg_free(rec.cast()) };
        check_st(st, &eb)?;
    }
    Ok((rec, gd, v))
}

/// Copies the `CChunkRef` slice from an opened `CGranuleView` header (capped at `max_chunks`).
pub fn granule_chunk_refs(v: &CGranuleView, max_chunks: usize) -> Vec<CChunkRef> {
    // SAFETY: `v.hdr` is followed by `nchunks` contiguous `CChunkRef` entries.
    unsafe {
        let nc = ((*v.hdr).nchunks as usize).min(max_chunks);
        slice::from_raw_parts(
            v.hdr
                .cast::<u8>()
                .add(core::mem::size_of::<CGranuleHeader>())
                .cast::<CChunkRef>(),
            nc,
        )
        .to_vec()
    }
}

/// Reads the pending delete chain of `(part_id, pd_head)`; returns `(recs_ptr, nrecs, npages)`.
/// C-ABI mirror of `SiftPlanPartList` (`src/col/f2/cache.h`, 32 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CPlanPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub nparts: c_int,
    pub _pad: u32,
    pub parts: *const CSiftPartDesc,
}

/// C-ABI mirror of `SiftPlanSnapshot` (`src/col/f2/cache.h`, 608 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CPlanSnap {
    pub _locator: [u32; 3],
    pub _pad0: u32,
    pub manifest_version: u64,
    pub _scope_dir_gen: u64,
    pub total_rows: u64,
    pub _total_dead: u64,
    pub _total_bytes: u64,
    pub _tail_appends: u64,
    pub _tail_stats: [u64; 2],
    pub _tail_stats_cached: bool,
    pub _pad1: [u8; 3],
    pub npartitions: c_int,
    pub partitions: *const CSiftPartitionEntry,
    pub partlists: *const CPlanPartList,
    pub tails: *const c_void,
    pub _rest: [u8; 496],
}

pub fn pend_del_read_chain_rs(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
) -> Result<(*mut CPendDelRec, c_int, c_int), SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.u[0] = part_id;
    c.u[1] = u64::from(pd_head);
    host_call(98, &mut c)?;
    Ok((c.p[1].cast(), c.i[0] as c_int, c.i[1] as c_int))
}

/// Reads the sorted pending-dead TIDs visible to `snap` for partition `e`.
pub fn pending_dead_vec_rs(
    rel: *mut c_void,
    e: &CSiftPartitionEntry,
    snap: *mut c_void,
) -> Result<Vec<u64>, SiftError> {
    let mut pend_ptr: *mut u64 = ptr::null_mut();
    let mut npend: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_f2_pending_dead` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_rs_f2_pending_dead(
                rel,
                (&raw const *e).cast(),
                snap,
                &mut npend,
                &mut pend_ptr,
                &mut eb,
            )
        },
        &eb,
    )?;
    if npend > 0 && !pend_ptr.is_null() {
        // SAFETY: `pend_ptr` has `npend` valid `u64` entries.
        Ok(unsafe { slice::from_raw_parts(pend_ptr, npend as usize) }.to_vec())
    } else {
        Ok(Vec::new())
    }
}

/// Fetches the cached `SiftPlanSnapshot` for `rel` in `CurrentMemoryContext`.
pub fn plan_cache_get_rs(rel: *mut c_void) -> Result<*mut c_void, SiftError> {
    let cx = pg_xact_ctx(0)?.cur_cx;
    let mut pc = F2tCall::default();
    pc.p[0] = rel;
    pc.p[1] = cx;
    host_call(113, &mut pc)?;
    Ok(pc.p[2])
}

/// Reads the deletion vector for part descriptor `d` using `sift_r3_dv_read_stream`.
pub fn dv_read_stream_rs(
    rel: *mut c_void,
    d: &CSiftPartDesc,
    rows: &[u16],
) -> Result<*mut crate::r3_f2_gp_ffi::delvec_ffi::CDv, SiftError> {
    let mut dv = ptr::null_mut();
    let mut slen = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_dv_read_stream` returns `SiftStatus`.
    check_st(
        unsafe {
            crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_read_stream(
                rel,
                (&raw const *d).cast::<CPartDesc>(),
                rows.as_ptr(),
                &mut slen,
                &mut dv,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(dv)
}

/// Helper for opening an index with `AccessShareLock` and `NoLock` on close.
pub fn open_idx_share_nolock(fcinfo: *mut c_void) -> Result<RelGuard, SiftError> {
    RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, 0)
}
