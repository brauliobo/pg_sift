//! Live C-ABI FFI cutover for `src/col/f2/agg/scope/merge.c`.
//!
//! Owns the `SiftScopeMerge` buffer in Rust (`Vec<MergeRow>`), tracks work_mem budget,
//! spills to PostgreSQL `tuplesort` through `SIFT_HOST_TRY`-guarded leaf hooks when over
//! budget, and merges identical `(key, month)` cubes via `sift_scube_merge`.

use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::r3_exec::{ScopeAggPlanItem, plan_scope_merge_shape};
use sift_f2_cube::shape::{SIFT_SLA_FLOAT, SIFT_SLA_SKIP};

use crate::f2::scope::legacy_r3::{
    Datum, Oid, R3ScopeAggDesc, R3ScopeSpecInfo, r3_pg_scope_agg_desc,
    r3_pg_scope_phase_visit_merge_sort, r3_pg_scope_spec_info,
};
use crate::f2_storage::cube::{SiftScopeCubeAccC, SiftScopeLeafAggC, SiftScopeShapeC};

use crate::f2::scope::common::SCOPE_FCLAUSE_DIST_NOTNULL;
use crate::f2::scope::common::SIFT_SCOPE_LAYOUT_MEAS;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_abi::agg::SAGG_COUNT_STAR;

/// Payload header serialized into PG tuplesort bytea when spilling.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct ScopeCubePayHdr {
    count: u64,
    nkeys: i64,
    ndset: [u32; 2],
    dset_overflow: [bool; 2],
}

#[derive(Debug)]
struct MergeRow {
    key: Datum,
    month: i32,
    count: u64,
    nkeys: i64,
    dset_overflow: [bool; 2],
    dset_ids: [Vec<i64>; 2],
    leaf: Vec<SiftScopeLeafAggC>,
}

/// Rust-owned state behind opaque `SiftScopeMerge *`.
#[derive(Debug)]
pub struct ScopeMergeState {
    pg_ctx: *mut c_void,
    rows: Vec<MergeRow>,
    used_bytes: usize,
    budget: usize,
    has_key: bool,
    key_byval: bool,
    key_len: i16,
    key_type: Oid,
    dset1_meas: i32,
    shape: SiftScopeShapeC,
    spilled: bool,
}

pub(crate) use crate::f2::scope::exec::run::r3_compat::*;

fn encode_payload(
    nmeas: usize,
    count: u64,
    nkeys: i64,
    dset_overflow: [bool; 2],
    dset_ids: [&[i64]; 2],
    leaf: &[SiftScopeLeafAggC],
    buf: &mut Vec<u8>,
) {
    buf.clear();
    let hdr = ScopeCubePayHdr {
        count,
        nkeys,
        ndset: [dset_ids[0].len() as u32, dset_ids[1].len() as u32],
        dset_overflow,
    };
    let lbytes = nmeas * size_of::<SiftScopeLeafAggC>();
    let d0bytes = core::mem::size_of_val(dset_ids[0]);
    let d1bytes = core::mem::size_of_val(dset_ids[1]);
    buf.reserve(size_of::<ScopeCubePayHdr>() + lbytes + d0bytes + d1bytes);
    // SAFETY: `hdr` is a `#[repr(C)]` POD struct read as raw bytes.
    let hdr_bytes = unsafe {
        slice::from_raw_parts((&raw const hdr).cast::<u8>(), size_of::<ScopeCubePayHdr>())
    };
    buf.extend_from_slice(hdr_bytes);
    if lbytes > 0 {
        // SAFETY: `leaf` has at least `nmeas` elements; `SiftScopeLeafAggC` is POD.
        let lb = unsafe { slice::from_raw_parts(leaf.as_ptr().cast::<u8>(), lbytes) };
        buf.extend_from_slice(lb);
    }
    for ids in dset_ids {
        if !ids.is_empty() {
            // SAFETY: `ids` is a valid slice of `i64`.
            let ib = unsafe {
                slice::from_raw_parts(ids.as_ptr().cast::<u8>(), core::mem::size_of_val(ids))
            };
            buf.extend_from_slice(ib);
        }
    }
}

fn take_dset(
    cube: &SiftScopeCubeAccC,
    src_d: u32,
    err: *mut SiftErrBuf,
) -> Result<(bool, Vec<i64>), SiftStatus> {
    if src_d >= u32::from(cube.shape.ndsets) {
        return Ok((true, Vec::new()));
    }
    let ds_ptr = cube.dset[src_d as usize];
    if ds_ptr.is_null() {
        return Ok((false, Vec::new()));
    }
    // SAFETY: `ds_ptr` is non-null and valid for the lifetime of `cube`.
    let ds = unsafe { &*ds_ptr };
    if ds.overflow {
        return Ok((true, Vec::new()));
    }
    let (n, ids_ptr) = if ds.sorted != ds.n {
        let mut n_out = 0u32;
        let mut ptr_out: *const i64 = ptr::null();
        // SAFETY: C helper calls `sift_scube_distinct` under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_merge_scube_distinct(cube, src_d, &mut n_out, &mut ptr_out, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        (n_out, ptr_out)
    } else {
        (ds.n, ds.ids as *const i64)
    };
    if n == 0 || ids_ptr.is_null() {
        return Ok((false, Vec::new()));
    }
    // SAFETY: `ids_ptr` holds `n` valid `i64`s.
    let ids = unsafe { slice::from_raw_parts(ids_ptr, n as usize) }.to_vec();
    Ok((false, ids))
}

fn fill_cube_dsets(
    dst: &mut SiftScopeCubeAccC,
    ndsets: u8,
    overflow: [bool; 2],
    ids: [&[i64]; 2],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    for d in 0..usize::from(ndsets).min(2) {
        if overflow[d] {
            // SAFETY: C helper appends overflow sentinel under `SIFT_HOST_TRY`.
            let st = unsafe { r3_pg_merge_scube_dset_append(dst, d as u32, ptr::null(), 1, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        } else if !ids[d].is_empty() {
            // SAFETY: `ids[d]` is a valid slice of `i64`.
            let st = unsafe {
                r3_pg_merge_scube_dset_append(
                    dst,
                    d as u32,
                    ids[d].as_ptr(),
                    ids[d].len() as u32,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        }
    }
    Ok(())
}

/// Begins a `SiftScopeMerge` session (`sift_scope_merge_begin`).
///
/// # Safety
/// `spec`, `out_merge`, and `err` must be valid pointers.
pub(super) fn read_scope_agg_items(
    spec: *const c_void,
) -> (R3ScopeSpecInfo, Vec<ScopeAggPlanItem>) {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `spec` is a valid `ScopeSpec *`.
    unsafe { r3_pg_scope_spec_info(spec, ptr::null(), &mut info) };
    let naggs = info.naggs.max(0) as usize;
    let mut aggs = Vec::with_capacity(naggs);
    for i in 0..naggs {
        let mut ad = R3ScopeAggDesc::default();
        // SAFETY: `i < info.naggs`.
        unsafe { r3_pg_scope_agg_desc(spec, i as i32, &mut ad) };
        aggs.push(ScopeAggPlanItem {
            kind: ad.kind,
            fclause: ad.fclause,
            attno: ad.attno,
            is_map: ad.is_map,
        });
    }
    (info, aggs)
}

/// Begins a streaming scope merge (`sift_scope_merge_begin`).
///
/// # Safety
/// `spec`, `out_merge`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_scope_merge_begin(
    spec: *const c_void,
    out_merge: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (info, aggs) = read_scope_agg_items(spec);
    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
    let plan = plan_scope_merge_shape(
        info.by_member,
        info.map_each,
        &info.map_slots[..nmap],
        &aggs,
    );
    let has_key = info.by_key || info.by_member;
    let key_type = if info.by_member { 20 } else { info.key_type }; // INT8OID = 20
    let mut key_len = 0i16;
    let mut key_byval = true;
    let mut budget = 0usize;
    let mut pg_ctx: *mut c_void = ptr::null_mut();
    // SAFETY: C helper initializes PG contexts & type cache under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe {
        r3_pg_merge_ctx_new(
            has_key,
            key_type,
            &mut key_len,
            &mut key_byval,
            &mut budget,
            &mut pg_ctx,
            err,
        )
    });
    let shape = SiftScopeShapeC {
        nmeas: plan.nmeas,
        ndsets: plan.ndsets,
        ..SiftScopeShapeC::default()
    };
    let state = Box::new(ScopeMergeState {
        pg_ctx,
        rows: Vec::new(),
        used_bytes: 0,
        budget,
        has_key,
        key_byval,
        key_len,
        key_type,
        dset1_meas: plan.dset1_meas,
        shape,
        spilled: false,
    });
    // SAFETY: `out_merge` is writable.
    unsafe {
        *out_merge = Box::into_raw(state).cast::<c_void>();
    }
    SiftStatus::Ok
}

/// Direct live export of `sift_scope_merge_dset1_meas`.
///
/// # Safety
/// `merge` must be a valid `ScopeMergeState` pointer returned by `sift_rs_scope_merge_begin`.
pub unsafe extern "C" fn sift_scope_merge_dset1_meas(merge: *const c_void) -> i32 {
    if merge.is_null() {
        return -1;
    }
    // SAFETY: `merge` is a valid `ScopeMergeState`.
    unsafe { (*merge.cast::<ScopeMergeState>()).dset1_meas }
}

/// Adds one cube slice to `merge` (`sift_scope_merge_add`).
///
/// # Safety
/// `merge`, `spec`, `cube`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_scope_merge_add(
    merge: *mut c_void,
    key: Datum,
    month: i32,
    spec: *const c_void,
    dset_filter_meas: i32,
    cube: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if merge.is_null() || cube.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: caller passes valid `ScopeMergeState` and `SiftScopeCubeAccC`.
    let m = unsafe { &mut *merge.cast::<ScopeMergeState>() };
    // SAFETY: caller passes valid `cube`.
    let c = unsafe { &*cube };
    if c.row_count == 0 {
        return SiftStatus::Ok;
    }
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `spec` is valid.
    unsafe { r3_pg_scope_spec_info(spec, ptr::null(), &mut info) };

    let mut dset_ovf = [false; 2];
    let mut dset_ids: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
    if m.shape.ndsets > 0 {
        match take_dset(c, 0, err) {
            Ok((ovf, ids)) => {
                dset_ovf[0] = ovf;
                dset_ids[0] = ids;
            }
            Err(st) => return st,
        }
    }
    if m.shape.ndsets >= 2 {
        let d1m = m.dset1_meas;
        if d1m >= 0 && c.shape.ndsets >= 2 && dset_filter_meas == d1m {
            match take_dset(c, 1, err) {
                Ok((ovf, ids)) => {
                    dset_ovf[1] = ovf;
                    dset_ids[1] = ids;
                }
                Err(st) => return st,
            }
        } else if d1m >= 0
            && (d1m as u16) < c.shape.nmeas
            && !c.leaf.is_null()
            && c.shape.ndsets >= 1
        {
            // SAFETY: `d1m < c.shape.nmeas`.
            let lf = unsafe { &*c.leaf.add(d1m as usize) };
            if (lf.zflags & SIFT_SLA_SKIP) == 0 && lf.nnull == 0 {
                match take_dset(c, 0, err) {
                    Ok((ovf, ids)) => {
                        dset_ovf[1] = ovf;
                        dset_ids[1] = ids;
                    }
                    Err(st) => return st,
                }
            } else {
                dset_ovf[1] = true;
            }
        } else {
            dset_ovf[1] = true;
        }
    }

    let nmeas = usize::from(m.shape.nmeas);
    let mut leaf = vec![SiftScopeLeafAggC::default(); nmeas.min(SIFT_SCOPE_LAYOUT_MEAS)];
    let naggs = info.naggs.max(0) as usize;
    for i in 0..naggs {
        let mut ad = R3ScopeAggDesc::default();
        // SAFETY: `i < naggs`.
        unsafe { r3_pg_scope_agg_desc(spec, i as i32, &mut ad) };
        if !ad.is_map
            && ad.kind != SAGG_COUNT_STAR
            && (ad.kind != SAGG_COUNT_DISTINCT || ad.fclause == SCOPE_FCLAUSE_DIST_NOTNULL)
            && ad.attno >= 0
        {
            let att = ad.attno as usize;
            if att < leaf.len() && !c.leaf.is_null() {
                // SAFETY: `att < c.shape.nmeas`.
                let l = unsafe { *c.leaf.add(att) };
                leaf[att] = l;
                if (l.zflags & SIFT_SLA_FLOAT) != 0 {
                    m.shape.float_meas.w[att / 64] |= 1u64 << (att & 63);
                }
            }
        }
    }
    if info.map_each {
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        for &slot in &info.map_slots[..nmap] {
            let att = usize::from(slot);
            if att < leaf.len() && !c.leaf.is_null() {
                // SAFETY: `att < c.shape.nmeas`.
                let l = unsafe { *c.leaf.add(att) };
                leaf[att] = l;
                if (l.zflags & SIFT_SLA_FLOAT) != 0 {
                    m.shape.float_meas.w[att / 64] |= 1u64 << (att & 63);
                }
            }
        }
    }

    if m.spilled {
        let mut pay = Vec::new();
        encode_payload(
            nmeas,
            c.row_count,
            1,
            dset_ovf,
            [&dset_ids[0], &dset_ids[1]],
            &leaf,
            &mut pay,
        );
        // SAFETY: C helper writes tuple into tuplesort under `SIFT_HOST_TRY`.
        return unsafe {
            r3_pg_merge_sort_put(
                m.pg_ctx,
                m.has_key,
                key,
                month,
                pay.as_ptr(),
                pay.len(),
                err,
            )
        };
    }

    let mut copied_key = key;
    let mut key_extra_bytes = 0usize;
    if m.has_key && !m.key_byval {
        // SAFETY: C helper copies datum into merge buffer context under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            r3_pg_merge_copy_key(
                m.pg_ctx,
                false,
                key,
                m.key_len,
                &mut copied_key,
                &mut key_extra_bytes,
                err,
            )
        });
    }
    let row_bytes = size_of::<MergeRow>()
        + leaf.len() * size_of::<SiftScopeLeafAggC>()
        + (dset_ids[0].len() + dset_ids[1].len()) * size_of::<i64>()
        + key_extra_bytes;
    m.used_bytes = m.used_bytes.saturating_add(row_bytes);
    m.rows.push(MergeRow {
        key: copied_key,
        month,
        count: c.row_count,
        nkeys: 1,
        dset_overflow: dset_ovf,
        dset_ids,
        leaf,
    });

    if m.used_bytes > m.budget {
        // SAFETY: phase counter visit does not throw.
        unsafe { r3_pg_scope_phase_visit_merge_sort() };
        // SAFETY: C helper creates PG tuplesort under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { r3_pg_merge_sort_begin(m.pg_ctx, m.has_key, m.key_type, err) });
        m.spilled = true;
        let mut pay = Vec::new();
        for row in m.rows.drain(..) {
            encode_payload(
                nmeas,
                row.count,
                row.nkeys,
                row.dset_overflow,
                [&row.dset_ids[0], &row.dset_ids[1]],
                &row.leaf,
                &mut pay,
            );
            // SAFETY: C helper inserts tuple into tuplesort under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                r3_pg_merge_sort_put(
                    m.pg_ctx,
                    m.has_key,
                    row.key,
                    row.month,
                    pay.as_ptr(),
                    pay.len(),
                    err,
                )
            });
        }
        m.used_bytes = 0;
        // SAFETY: resets merge buffer MemoryContext (non-throwing).
        unsafe { r3_pg_merge_reset_buf(m.pg_ctx) };
    }
    SiftStatus::Ok
}

fn emit_spilled(
    m: &mut ScopeMergeState,
    emit_fn: *const c_void,
    arg: *mut c_void,
    nkeys_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C helper calls `tuplesort_performsort` under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { r3_pg_merge_sort_perform(m.pg_ctx, err) });
    let nmeas = usize::from(m.shape.nmeas);
    let lbytes = nmeas * size_of::<SiftScopeLeafAggC>();
    let mut cur_key: Datum = 0;
    let mut cur_month: i32 = 0;
    let mut cur_nkeys: i64 = 0;
    let mut have = false;
    // SAFETY: zero-initialized cube initialized via `r3_pg_merge_scube_init` before use.
    let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };

    loop {
        let mut k: Datum = 0;
        let mut mo: i32 = 0;
        let mut pay_ptr: *const u8 = ptr::null();
        let mut pay_len: usize = 0;
        let mut got = false;
        // SAFETY: C helper fetches next tuple from tuplesort under `SIFT_HOST_TRY`.
        let st = unsafe {
            r3_pg_merge_sort_next(
                m.pg_ctx,
                m.has_key,
                &mut k,
                &mut mo,
                &mut pay_ptr,
                &mut pay_len,
                &mut got,
                err,
            )
        };
        if st != SiftStatus::Ok {
            if have {
                // SAFETY: frees active cube on error unwind.
                unsafe { r3_pg_merge_scube_free(&mut cube) };
            }
            return st;
        }
        if !got {
            break;
        }
        // SAFETY: `pay_ptr` holds `pay_len` valid bytes from PG bytea.
        let pay = unsafe { slice::from_raw_parts(pay_ptr, pay_len) };
        let mut hdr = ScopeCubePayHdr::default();
        // SAFETY: `ScopeCubePayHdr` is POD and fits at the start of `pay`.
        unsafe {
            ptr::copy_nonoverlapping(
                pay.as_ptr(),
                (&raw mut hdr).cast::<u8>(),
                size_of::<ScopeCubePayHdr>(),
            );
        }
        // SAFETY: zeroed cube initialized immediately below.
        let mut row_cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        // SAFETY: initializes `row_cube` under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_merge_scube_init(&mut row_cube, m.shape, err) };
        if st != SiftStatus::Ok {
            if have {
                // SAFETY: frees active cube.
                unsafe { r3_pg_merge_scube_free(&mut cube) };
            }
            return st;
        }
        row_cube.row_count = hdr.count;
        if lbytes > 0 && !row_cube.leaf.is_null() {
            // SAFETY: `pay` contains `lbytes` after `hdr`; `row_cube.leaf` has `nmeas` entries.
            unsafe {
                ptr::copy_nonoverlapping(
                    pay.as_ptr().add(size_of::<ScopeCubePayHdr>()),
                    row_cube.leaf.cast::<u8>(),
                    lbytes,
                );
            }
        }
        let mut doff = size_of::<ScopeCubePayHdr>() + lbytes;
        for d in 0..usize::from(m.shape.ndsets).min(2) {
            let dlen = hdr.ndset[d] as usize;
            let dbytes = dlen * size_of::<i64>();
            if hdr.dset_overflow[d] {
                // SAFETY: appends overflow marker under `SIFT_HOST_TRY`.
                let st = unsafe {
                    r3_pg_merge_scube_dset_append(&mut row_cube, d as u32, ptr::null(), 1, err)
                };
                if st != SiftStatus::Ok {
                    // SAFETY: cleanup on error.
                    unsafe {
                        r3_pg_merge_scube_free(&mut row_cube);
                        if have {
                            r3_pg_merge_scube_free(&mut cube);
                        }
                    }
                    return st;
                }
            } else if dlen > 0 {
                let mut tmp = vec![0i64; dlen];
                // SAFETY: copies `dbytes` into aligned `tmp`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        pay.as_ptr().add(doff),
                        tmp.as_mut_ptr().cast::<u8>(),
                        dbytes,
                    );
                }
                // SAFETY: appends `tmp` under `SIFT_HOST_TRY`.
                let st = unsafe {
                    r3_pg_merge_scube_dset_append(
                        &mut row_cube,
                        d as u32,
                        tmp.as_ptr(),
                        hdr.ndset[d],
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    // SAFETY: cleanup on error.
                    unsafe {
                        r3_pg_merge_scube_free(&mut row_cube);
                        if have {
                            r3_pg_merge_scube_free(&mut cube);
                        }
                    }
                    return st;
                }
            }
            doff += dbytes;
        }

        let same = if have && cur_month == mo {
            if !m.has_key {
                true
            } else {
                let mut cmp = 0i32;
                // SAFETY: compares datums under `SIFT_HOST_TRY`.
                let st = unsafe { r3_pg_merge_cmp_key(m.pg_ctx, cur_key, k, &mut cmp, err) };
                if st != SiftStatus::Ok {
                    // SAFETY: cleanup on error.
                    unsafe {
                        r3_pg_merge_scube_free(&mut row_cube);
                        r3_pg_merge_scube_free(&mut cube);
                    }
                    return st;
                }
                cmp == 0
            }
        } else {
            false
        };

        if same {
            cur_nkeys += hdr.nkeys;
            // SAFETY: merges `row_cube` into `cube` under `SIFT_HOST_TRY`.
            let st = unsafe { r3_pg_merge_scube_merge(&mut cube, &row_cube, err) };
            // SAFETY: frees temporary `row_cube`.
            unsafe { r3_pg_merge_scube_free(&mut row_cube) };
            if st != SiftStatus::Ok {
                // SAFETY: frees `cube`.
                unsafe { r3_pg_merge_scube_free(&mut cube) };
                return st;
            }
            continue;
        }
        if have {
            if !nkeys_out.is_null() {
                // SAFETY: `nkeys_out` is writable.
                unsafe {
                    *nkeys_out = cur_nkeys;
                }
            }
            // SAFETY: invokes C emit callback under `SIFT_HOST_TRY`.
            let st = unsafe { r3_pg_merge_emit_cb(emit_fn, arg, cur_key, cur_month, &cube, err) };
            // SAFETY: frees finished group cube & resets group context.
            unsafe {
                r3_pg_merge_scube_free(&mut cube);
                r3_pg_merge_reset_grp(m.pg_ctx);
            }
            if st != SiftStatus::Ok {
                // SAFETY: frees pending `row_cube`.
                unsafe { r3_pg_merge_scube_free(&mut row_cube) };
                return st;
            }
        }
        if m.has_key && !m.key_byval {
            let mut dummy = 0usize;
            // SAFETY: copies datum into group context under `SIFT_HOST_TRY`.
            let st = unsafe {
                r3_pg_merge_copy_key(m.pg_ctx, true, k, m.key_len, &mut cur_key, &mut dummy, err)
            };
            if st != SiftStatus::Ok {
                // SAFETY: frees pending `row_cube`.
                unsafe { r3_pg_merge_scube_free(&mut row_cube) };
                return st;
            }
        } else {
            cur_key = k;
        }
        cur_month = mo;
        cur_nkeys = hdr.nkeys;
        cube = row_cube;
        have = true;
    }

    if have {
        if !nkeys_out.is_null() {
            // SAFETY: `nkeys_out` is writable.
            unsafe {
                *nkeys_out = cur_nkeys;
            }
        }
        // SAFETY: invokes C emit callback under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_merge_emit_cb(emit_fn, arg, cur_key, cur_month, &cube, err) };
        // SAFETY: frees last group cube.
        unsafe { r3_pg_merge_scube_free(&mut cube) };
        crate::try_status!(st);
    }
    SiftStatus::Ok
}

fn build_row_cube(
    shape: SiftScopeShapeC,
    nmeas: usize,
    row: &MergeRow,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeCubeAccC, SiftStatus> {
    // SAFETY: initialized via `r3_pg_merge_scube_init`.
    let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    // SAFETY: initializes `cube` under `SIFT_HOST_TRY`.
    let st = unsafe { r3_pg_merge_scube_init(&mut cube, shape, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    cube.row_count = row.count;
    if nmeas > 0 && !cube.leaf.is_null() {
        // SAFETY: copies `nmeas` leaves into `cube.leaf`.
        unsafe {
            ptr::copy_nonoverlapping(row.leaf.as_ptr(), cube.leaf, nmeas);
        }
    }
    if let Err(st) = fill_cube_dsets(
        &mut cube,
        shape.ndsets,
        row.dset_overflow,
        [&row.dset_ids[0], &row.dset_ids[1]],
        err,
    ) {
        // SAFETY: frees `cube`.
        unsafe { r3_pg_merge_scube_free(&mut cube) };
        return Err(st);
    }
    Ok(cube)
}

fn emit_in_memory(
    m: &mut ScopeMergeState,
    emit_fn: *const c_void,
    arg: *mut c_void,
    nkeys_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let n = m.rows.len();
    if n == 0 {
        return SiftStatus::Ok;
    }
    let mut order: Vec<usize> = (0..n).collect();
    let mut cmp_err: Option<SiftStatus> = None;
    let rows = &m.rows;
    let pg_ctx = m.pg_ctx;
    let has_key = m.has_key;
    order.sort_by(|&ai, &bi| {
        if cmp_err.is_some() {
            return Ordering::Equal;
        }
        let a = &rows[ai];
        let b = &rows[bi];
        if has_key {
            let mut c = 0i32;
            // SAFETY: C helper compares datums under `SIFT_HOST_TRY`.
            let st = unsafe { r3_pg_merge_cmp_key(pg_ctx, a.key, b.key, &mut c, err) };
            if st != SiftStatus::Ok {
                cmp_err = Some(st);
                return Ordering::Equal;
            }
            if c != 0 {
                return c.cmp(&0);
            }
        }
        a.month.cmp(&b.month)
    });
    if let Some(st) = cmp_err {
        return st;
    }

    let nmeas = usize::from(m.shape.nmeas);
    let mut at = 0usize;
    while at < n {
        let first = &rows[order[at]];
        at += 1;
        let mut cube = match build_row_cube(m.shape, nmeas, first, err) {
            Ok(c) => c,
            Err(st) => return st,
        };
        let mut nkeys = first.nkeys;

        while at < n {
            let row = &rows[order[at]];
            let same = if row.month != first.month {
                false
            } else if !has_key {
                true
            } else {
                let mut c = 0i32;
                // SAFETY: compares datums under `SIFT_HOST_TRY`.
                let st = unsafe { r3_pg_merge_cmp_key(pg_ctx, first.key, row.key, &mut c, err) };
                if st != SiftStatus::Ok {
                    // SAFETY: frees `cube`.
                    unsafe { r3_pg_merge_scube_free(&mut cube) };
                    return st;
                }
                c == 0
            };
            if !same {
                break;
            }
            at += 1;
            nkeys += row.nkeys;
            let mut next = match build_row_cube(m.shape, nmeas, row, err) {
                Ok(c) => c,
                Err(st) => {
                    // SAFETY: frees `cube`.
                    unsafe { r3_pg_merge_scube_free(&mut cube) };
                    return st;
                }
            };
            // SAFETY: merges `next` into `cube` under `SIFT_HOST_TRY`.
            let st = unsafe { r3_pg_merge_scube_merge(&mut cube, &next, err) };
            // SAFETY: frees `next`.
            unsafe { r3_pg_merge_scube_free(&mut next) };
            if st != SiftStatus::Ok {
                // SAFETY: frees `cube`.
                unsafe { r3_pg_merge_scube_free(&mut cube) };
                return st;
            }
        }
        if !nkeys_out.is_null() {
            // SAFETY: `nkeys_out` is writable.
            unsafe {
                *nkeys_out = nkeys;
            }
        }
        // SAFETY: invokes C emit callback under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_merge_emit_cb(emit_fn, arg, first.key, first.month, &cube, err) };
        // SAFETY: frees `cube`.
        unsafe { r3_pg_merge_scube_free(&mut cube) };
        crate::try_status!(st);
    }
    SiftStatus::Ok
}

/// Emits all merged cubes and consumes `merge` (`sift_scope_merge_emit_counted`).
///
/// # Safety
/// `merge` must be a valid `ScopeMergeState` pointer (consumed on return).
pub unsafe extern "C" fn sift_rs_scope_merge_emit_counted(
    merge: *mut c_void,
    emit_fn: *const c_void,
    arg: *mut c_void,
    nkeys_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if merge.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: takes ownership of `ScopeMergeState` allocated in `sift_rs_scope_merge_begin`.
    let mut state = unsafe { Box::from_raw(merge.cast::<ScopeMergeState>()) };
    let st = if state.spilled {
        emit_spilled(&mut state, emit_fn, arg, nkeys_out, err)
    } else {
        emit_in_memory(&mut state, emit_fn, arg, nkeys_out, err)
    };
    // SAFETY: frees PG tuplesort/contexts cleanly regardless of status.
    unsafe { r3_pg_merge_ctx_free(state.pg_ctx) };
    st
}

/// Direct live export of `sift_scope_merge_free`.
///
/// # Safety
/// `merge` must be null or a valid `ScopeMergeState` pointer.
pub unsafe extern "C" fn sift_scope_merge_free(merge: *mut c_void) {
    if merge.is_null() {
        return;
    }
    // SAFETY: takes ownership and frees PG context + Rust `ScopeMergeState`.
    let state = unsafe { Box::from_raw(merge.cast::<ScopeMergeState>()) };
    // SAFETY: frees PG context cleanly (non-throwing cleanup).
    unsafe { r3_pg_merge_ctx_free(state.pg_ctx) };
}
