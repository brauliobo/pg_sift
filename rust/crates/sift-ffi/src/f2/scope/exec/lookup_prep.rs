//! Live C-ABI FFI cutover for `src/col/f2/agg/scope/{lookup_prep,lookup}.c`.
//!
//! Owns `SiftScopeLookupState` (hash tables for each deferred unique lookup join)
//! and `LookupAccum` (open-addressing group-by bucket table) completely in Rust,
//! calling `SIFT_HOST_TRY`-guarded PG hooks only for PG datum hash/eq/copy/eval/emit.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::r3_exec::{
    SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MEMBER, fmix64, lookup_table_array_bytes, mix_hash_component,
};

use crate::f2::scope::common::{
    Datum, Oid, R3ScopeAggDesc, R3ScopeSpecInfo, ScopeAggAccC, check_interrupts,
    r3_pg_scope_spec_info,
};
use crate::f2::storage::cube::core::SiftMeasMaskC;

pub(crate) use crate::f2::scope::common::SCOPE_LOOKUP_MAX_KEYS;
const SIFT_SCOPE_LOOKUP_MAX_ROWS: usize = 16384;
pub(crate) use crate::f2::scope::common::SIFT_SCOPE_LAYOUT_MEAS;

#[inline]
const fn lkey_is_int(kind: u8) -> bool {
    kind == SCOPE_LKEY_DIM_INT || kind == SCOPE_LKEY_MEMBER
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct R3LookupJoinSpec {
    pub nkeys: i32,
    pub nout: i32,
    pub left: bool,
    pub key_kind: [u8; SCOPE_LOOKUP_MAX_KEYS],
    pub key_dim: [i32; SCOPE_LOOKUP_MAX_KEYS],
    pub key_coll: [Oid; SCOPE_LOOKUP_MAX_KEYS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct R3LookupGroupSpec {
    pub lookup: i32,
    pub attr: i32,
    pub is_key: bool,
    pub has_map_key: bool,
    pub typid: Oid,
    pub coll: Oid,
}

#[derive(Debug)]
pub(crate) struct LookupTable {
    pub(crate) nkeys: usize,
    pub(crate) nout: usize,
    pub(crate) key_kind: [u8; SCOPE_LOOKUP_MAX_KEYS],
    pub(crate) key_coll: [Oid; SCOPE_LOOKUP_MAX_KEYS],
    pub(crate) cap: usize,
    pub(crate) nrows: usize,
    pub(crate) used: Vec<u8>,
    pub(crate) ikeys: Vec<i64>,
    pub(crate) tkeys: Vec<Datum>,
    pub(crate) vals: Vec<Datum>,
    pub(crate) nulls: Vec<bool>,
}

/// Rust-owned state behind opaque `SiftScopeLookupState *`.
#[derive(Debug)]
pub struct LookupState {
    pub(crate) pg_ctx: *mut c_void,
    pub(crate) tables: Vec<LookupTable>,
    pub(crate) group_specs: Vec<R3LookupGroupSpec>,
    pub(crate) group_null_val: Vec<Datum>,
    pub(crate) group_null_isnull: Vec<bool>,
    pub(crate) map_key_datums: Vec<Datum>,
    pub(crate) map_null_vals: Vec<Vec<Datum>>,
    pub(crate) map_null_nulls: Vec<Vec<bool>>,
}

pub(crate) struct LookupBucket {
    pub(crate) map_grp: i32,
    pub(crate) bucket: i32,
    pub(crate) member_id: i64,
    pub(crate) dvals: Vec<Datum>,
    pub(crate) dnulls: Vec<bool>,
    pub(crate) lvals: Vec<Datum>,
    pub(crate) lnulls: Vec<bool>,
    pub(crate) has_rows: bool,
    pub(crate) map_gen: u32,
    pub(crate) aggs: Vec<ScopeAggAccC>,
}

pub(crate) struct LookupAccum {
    pub(crate) key: Datum,
    pub(crate) grain: u32,
    pub(crate) slot_grp: [i32; SIFT_SCOPE_LAYOUT_MEAS],
    pub(crate) grp_rep: [i32; SIFT_SCOPE_LAYOUT_MEAS],
    pub(crate) ht_cap: usize,
    pub(crate) ht: Vec<u32>,
    pub(crate) buckets: Vec<LookupBucket>,
    pub(crate) entry_sz: usize,
    pub(crate) budget: usize,
    pub(crate) dvals: Vec<Datum>,
    pub(crate) dnulls: Vec<bool>,
    pub(crate) lvals: Vec<Datum>,
    pub(crate) lnulls: Vec<bool>,
    pub(crate) float_meas: SiftMeasMaskC,
    pub(crate) has_float_meas: bool,
    pub(crate) has_dist: bool,
    pub(crate) member_seq: i32,
    pub(crate) map_gen: u32,
    pub(crate) aggs_desc: Vec<R3ScopeAggDesc>,
    pub(crate) lookup_specs: Vec<R3LookupJoinSpec>,
}

pub(crate) use crate::f2::scope::exec::run::r3_compat::*;

pub(crate) fn table_tuple_hash(
    pg_ctx: *const c_void,
    tbl: &LookupTable,
    ik: &[i64],
    tk: &[Datum],
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut hash = 0u32;
    for j in 0..tbl.nkeys {
        let h = if lkey_is_int(tbl.key_kind[j]) {
            fmix64(ik[j] as u64) as u32
        } else {
            let mut hv = 0u32;
            // SAFETY: hashes text datum under `SIFT_HOST_TRY`.
            let st =
                unsafe { r3_pg_lookup_text_hash(pg_ctx, tbl.key_coll[j], tk[j], &mut hv, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            hv
        };
        hash = mix_hash_component(
            hash,
            h,
            ((j + 1) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        );
    }
    Ok(hash)
}

pub(crate) fn table_tuple_eq(
    pg_ctx: *const c_void,
    tbl: &LookupTable,
    slot: usize,
    ik: &[i64],
    tk: &[Datum],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let base = slot * tbl.nkeys;
    for j in 0..tbl.nkeys {
        if lkey_is_int(tbl.key_kind[j]) {
            if tbl.ikeys[base + j] != ik[j] {
                return Ok(false);
            }
        } else {
            let mut eq = false;
            // SAFETY: compares text datums under `SIFT_HOST_TRY`.
            let st = unsafe {
                r3_pg_lookup_text_eq(
                    pg_ctx,
                    tbl.key_coll[j],
                    tbl.tkeys[base + j],
                    tk[j],
                    &mut eq,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if !eq {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn table_insert(
    pg_ctx: *const c_void,
    tbl: &mut LookupTable,
    used_bytes: &mut usize,
    budget: usize,
    ik: &[i64],
    tk: &[Datum],
    vals: &[Datum],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let nk = tbl.nkeys;
    let no = tbl.nout;
    if tbl.nrows * 2 >= tbl.cap {
        let old_cap = tbl.cap;
        let new_cap = old_cap * 2;
        let old_bytes = lookup_table_array_bytes(old_cap as u32, nk, no);
        let new_bytes = lookup_table_array_bytes(new_cap as u32, nk, no);
        if *used_bytes + new_bytes > budget {
            return Ok(false);
        }
        let mut nused = vec![0u8; new_cap];
        let mut nik = vec![0i64; new_cap * nk];
        let mut ntk = vec![0usize; new_cap * nk];
        let mut nv = vec![0usize; new_cap * no];
        let mut nn = vec![false; new_cap * no];
        let nmask = new_cap - 1;
        for i in 0..old_cap {
            if tbl.used[i] == 0 {
                continue;
            }
            let h0 = table_tuple_hash(
                pg_ctx,
                tbl,
                &tbl.ikeys[i * nk..(i + 1) * nk],
                &tbl.tkeys[i * nk..(i + 1) * nk],
                err,
            )?;
            let mut h = (h0 as usize) & nmask;
            while nused[h] != 0 {
                h = (h + 1) & nmask;
            }
            nused[h] = 1;
            nik[h * nk..(h + 1) * nk].copy_from_slice(&tbl.ikeys[i * nk..(i + 1) * nk]);
            ntk[h * nk..(h + 1) * nk].copy_from_slice(&tbl.tkeys[i * nk..(i + 1) * nk]);
            if no > 0 {
                nv[h * no..(h + 1) * no].copy_from_slice(&tbl.vals[i * no..(i + 1) * no]);
                nn[h * no..(h + 1) * no].copy_from_slice(&tbl.nulls[i * no..(i + 1) * no]);
            }
        }
        tbl.used = nused;
        tbl.ikeys = nik;
        tbl.tkeys = ntk;
        tbl.vals = nv;
        tbl.nulls = nn;
        tbl.cap = new_cap;
        *used_bytes = *used_bytes + new_bytes - old_bytes;
    }
    let mask = tbl.cap - 1;
    let mut h = (table_tuple_hash(pg_ctx, tbl, ik, tk, err)? as usize) & mask;
    while tbl.used[h] != 0 {
        if table_tuple_eq(pg_ctx, tbl, h, ik, tk, err)? {
            return Ok(false);
        }
        h = (h + 1) & mask;
    }
    tbl.used[h] = 1;
    tbl.ikeys[h * nk..(h + 1) * nk].copy_from_slice(&ik[..nk]);
    tbl.tkeys[h * nk..(h + 1) * nk].copy_from_slice(&tk[..nk]);
    if no > 0 {
        tbl.vals[h * no..(h + 1) * no].copy_from_slice(&vals[..no]);
        tbl.nulls[h * no..(h + 1) * no].copy_from_slice(&nulls[..no]);
    }
    tbl.nrows += 1;
    Ok(true)
}

/// Direct live export of `sift_f2_scope_lookup_free`.
///
/// # Safety
/// `ls_ptr` may be null or point to a `LookupState *` allocated by `sift_rs_scope_lookup_prepare`.
pub unsafe extern "C" fn sift_f2_scope_lookup_free(ls_ptr: *mut *mut c_void) {
    if ls_ptr.is_null() {
        return;
    }
    // SAFETY: `ls_ptr` is a valid pointer to `*mut c_void`.
    let raw = unsafe { *ls_ptr };
    if raw.is_null() {
        return;
    }
    // SAFETY: clears caller slot and drops owned `LookupState`.
    unsafe {
        *ls_ptr = ptr::null_mut();
        let state = Box::from_raw(raw.cast::<LookupState>());
        r3_pg_lookup_ctx_free(state.pg_ctx);
    }
}

/// Live C-ABI cutover of `sift_f2_scope_lookup_prepare`.
///
/// # Safety
/// `css`, `sp`, `out`, `ok_out`, `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_scope_lookup_prepare(
    css: *mut c_void,
    sp: *const c_void,
    out: *mut *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: frees any prior lookup state cleanly.
    unsafe { sift_f2_scope_lookup_free(out) };
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` is valid.
    unsafe { r3_pg_scope_spec_info(sp, ptr::null(), &mut info) };
    let mut budget = 0usize;
    let mut pg_ctx: *mut c_void = ptr::null_mut();
    // SAFETY: creates PG lookup MemoryContext under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { r3_pg_lookup_ctx_new(css, sp, &mut budget, &mut pg_ctx, err) });

    let nlookups = info.nlookups.max(0) as usize;
    let nlg = info.nlookup_groups.max(0) as usize;
    let nmap = info.nmap_active.max(0) as usize;
    let mut used_bytes = size_of::<LookupState>() + nlookups * size_of::<LookupTable>() + nlg * 32;
    let mut map_key_datums = vec![0usize; if info.map_each { nmap } else { 0 }];
    if info.map_each && nmap > 0 {
        used_bytes += nmap * size_of::<Datum>();
        // SAFETY: populates `map_key_datums` under `SIFT_HOST_TRY`.
        let st =
            unsafe { r3_pg_lookup_map_keys_init(pg_ctx, sp, map_key_datums.as_mut_ptr(), err) };
        if st != SiftStatus::Ok {
            // SAFETY: cleanup PG context.
            unsafe { r3_pg_lookup_ctx_free(pg_ctx) };
            return st;
        }
    }

    let mut tables = Vec::with_capacity(nlookups);
    let mut failed = false;
    for k in 0..nlookups {
        let mut spec = R3LookupJoinSpec::default();
        // SAFETY: `k < nlookups`.
        unsafe { r3_pg_lookup_join_spec(sp, k as i32, &mut spec) };
        let nk = spec.nkeys.max(0) as usize;
        let no = spec.nout.max(0) as usize;
        let cap = 16usize;
        let init_bytes = lookup_table_array_bytes(cap as u32, nk, no);
        if used_bytes + init_bytes > budget {
            failed = true;
            break;
        }
        used_bytes += init_bytes;
        let mut tbl_ok = false;
        // SAFETY: validates child tupledesc & type cache under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_lookup_begin_table(pg_ctx, css, sp, k as i32, &mut tbl_ok, err) };
        if st != SiftStatus::Ok {
            // SAFETY: cleanup PG context.
            unsafe { r3_pg_lookup_ctx_free(pg_ctx) };
            return st;
        }
        if !tbl_ok {
            failed = true;
            break;
        }
        let mut tbl = LookupTable {
            nkeys: nk,
            nout: no,
            key_kind: spec.key_kind,
            key_coll: spec.key_coll,
            cap,
            nrows: 0,
            used: vec![0u8; cap],
            ikeys: vec![0i64; cap * nk],
            tkeys: vec![0usize; cap * nk],
            vals: vec![0usize; cap * no],
            nulls: vec![false; cap * no],
        };
        let mut ik = [0i64; SCOPE_LOOKUP_MAX_KEYS];
        let mut tk = [0usize; SCOPE_LOOKUP_MAX_KEYS];
        let mut ov = vec![0usize; no];
        let mut on = vec![false; no];
        let mk_ptr = if map_key_datums.is_empty() {
            ptr::null()
        } else {
            map_key_datums.as_ptr()
        };
        loop {
            if let Err(st) = check_interrupts(err) {
                // SAFETY: cleanup PG context.
                unsafe { r3_pg_lookup_ctx_free(pg_ctx) };
                return st;
            }
            let mut row_st = 0i32;
            // SAFETY: reads next lookup child tuple under `SIFT_HOST_TRY`.
            let st = unsafe {
                r3_pg_lookup_next_row(
                    pg_ctx,
                    sp,
                    k as i32,
                    mk_ptr,
                    nmap as i32,
                    ik.as_mut_ptr(),
                    tk.as_mut_ptr(),
                    if ov.is_empty() {
                        ptr::null_mut()
                    } else {
                        ov.as_mut_ptr()
                    },
                    if on.is_empty() {
                        ptr::null_mut()
                    } else {
                        on.as_mut_ptr()
                    },
                    &mut used_bytes,
                    budget,
                    &mut row_st,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                // SAFETY: cleanup PG context.
                unsafe { r3_pg_lookup_ctx_free(pg_ctx) };
                return st;
            }
            match row_st {
                0 => break,
                2 => continue,
                1 => {
                    if tbl.nrows >= SIFT_SCOPE_LOOKUP_MAX_ROWS {
                        failed = true;
                        break;
                    }
                    match table_insert(
                        pg_ctx,
                        &mut tbl,
                        &mut used_bytes,
                        budget,
                        &ik,
                        &tk,
                        &ov,
                        &on,
                        err,
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            failed = true;
                            break;
                        }
                        Err(st) => {
                            // SAFETY: cleanup PG context.
                            unsafe { r3_pg_lookup_ctx_free(pg_ctx) };
                            return st;
                        }
                    }
                }
                _ => {
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            break;
        }
        tables.push(tbl);
    }
    if failed {
        // SAFETY: cleanup PG context.
        unsafe {
            r3_pg_lookup_ctx_free(pg_ctx);
            *ok_out = false;
        }
        return SiftStatus::Ok;
    }

    let mut group_specs = Vec::with_capacity(nlg);
    for s in 0..nlg {
        let mut gs = R3LookupGroupSpec::default();
        // SAFETY: `s < nlg`.
        unsafe { r3_pg_lookup_group_spec(sp, s as i32, &mut gs) };
        group_specs.push(gs);
    }
    let mut group_null_val = vec![0usize; nlg];
    let mut group_null_isnull = vec![false; nlg];
    let mut grp_ok = false;
    // SAFETY: initializes lookup group hash/eq cache and non-map null expressions under `SIFT_HOST_TRY`.
    let st = unsafe {
        r3_pg_lookup_init_groups(
            pg_ctx,
            css,
            sp,
            if group_null_val.is_empty() {
                ptr::null_mut()
            } else {
                group_null_val.as_mut_ptr()
            },
            if group_null_isnull.is_empty() {
                ptr::null_mut()
            } else {
                group_null_isnull.as_mut_ptr()
            },
            &mut grp_ok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        // SAFETY: cleanup PG context.
        unsafe { r3_pg_lookup_ctx_free(pg_ctx) };
        return st;
    }
    if !grp_ok {
        // SAFETY: cleanup PG context.
        unsafe {
            r3_pg_lookup_ctx_free(pg_ctx);
            *ok_out = false;
        }
        return SiftStatus::Ok;
    }

    let mut map_null_vals = vec![Vec::new(); nlg];
    let mut map_null_nulls = vec![Vec::new(); nlg];
    for (s, gs) in group_specs.iter().enumerate() {
        let mut lspec = R3LookupJoinSpec::default();
        // SAFETY: `gs.lookup < nlookups`.
        unsafe { r3_pg_lookup_join_spec(sp, gs.lookup, &mut lspec) };
        if !lspec.left || !gs.has_map_key || nmap == 0 {
            continue;
        }
        let mut mv = vec![0usize; nmap];
        let mut mn = vec![false; nmap];
        for ms in 0..nmap {
            // SAFETY: evaluates per-map-slot null expression under `SIFT_HOST_TRY`.
            let st = unsafe {
                r3_pg_lookup_eval_map_null(
                    pg_ctx,
                    css,
                    sp,
                    s as i32,
                    ms as i32,
                    &mut mv[ms],
                    &mut mn[ms],
                    err,
                )
            };
            if st != SiftStatus::Ok {
                // SAFETY: cleanup PG context.
                unsafe { r3_pg_lookup_ctx_free(pg_ctx) };
                return st;
            }
        }
        map_null_vals[s] = mv;
        map_null_nulls[s] = mn;
    }

    let state = Box::new(LookupState {
        pg_ctx,
        tables,
        group_specs,
        group_null_val,
        group_null_isnull,
        map_key_datums,
        map_null_vals,
        map_null_nulls,
    });
    // SAFETY: `out` and `ok_out` are writable.
    unsafe {
        *out = Box::into_raw(state).cast::<c_void>();
        *ok_out = true;
    }
    SiftStatus::Ok
}
