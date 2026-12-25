//! Live Rust replacement for `src/col/f2/cube/route.c`.
//!
//! `SEC_SCOPE_ENT_ROUTE` writer, fenced lookup, `SiftScopePairMap` probe
//! backing, and route merge.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_ENT_ROUTE_EXACT, SIFT_ENT_ROUTE_FENCE, SIFT_ENT_ROUTE_HAS_PARTS, SIFT_ENT_ROUTE_MAGIC,
    SIFT_ENT_ROUTE_MULT, SIFT_ENT_ROUTE_MULTI, SIFT_ENT_ROUTE_PARTS_MAGIC, SIFT_ENT_ROUTE_VER,
    SIFT_GRANULE_ROW_BITS, SIFT_HOMES_LACK, SIFT_HOMES_OTHER, SIFT_SMETA_MULTISET, SiftEntHomeC,
    SiftEntRouteHeaderC, SiftEntRoutePartRecC, SiftEntRoutePartTripleC, SiftEntRoutePartsHdrC,
    SiftHomeSetC, SiftRouteViewC, SiftScopeGranHeadC, SiftScopeMemberSpanC, SiftScopePairMapC,
    SiftScopeSectionC, sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_gran_source_runs,
    sift_f2a_meta_route_info, sift_f2a_pck2_exact, sift_f2a_pck2_lookup, sift_f2a_pck2_pairmap,
    sift_f2a_route_init_probe, sift_f2a_scope_write, sift_f2a_scope_write_pad,
    sift_f2a_scsort_init_route, sift_f2a_scsort_put, sift_f2a_section_len,
};
use crate::f2a_cube_ffi::pairmap::{spm_next_res, spm_owners_res};
use crate::f2a_cube_ffi::{align8_u64, palloc_in, pfree, set_err, set_err_hint};

pub(crate) mod ops;

pub(crate) use ops::*;
pub use ops::{
    sift_rs_f2a_ent_route_lookup, sift_rs_f2a_ent_route_merge, sift_rs_f2a_ent_route_view_homes,
    sift_rs_f2a_route_key, sift_rs_f2a_route_member, sift_rs_f2a_route_ordinal,
    sift_rs_f2a_scope_ent_route, sift_rs_f2a_scope_ent_route_gen, sift_rs_f2a_scope_member_keys,
    sift_rs_f2a_scope_member_keys_exact, sift_rs_f2a_scope_member_pairmap,
};

#[inline]
fn home_cmp(a: &SiftEntHomeC, b: &SiftEntHomeC) -> Ordering {
    a.entity_id
        .cmp(&b.entity_id)
        .then_with(|| a.home.cmp(&b.home))
}

/// # Safety
/// `a` and `b` must point to valid `SiftEntRoutePartRecC`.
pub unsafe extern "C" fn sift_ent_route_part_rec_cmp(a: *const c_void, b: *const c_void) -> i32 {
    // SAFETY: caller passes valid pointers.
    let (x, y) = unsafe {
        (
            &*(a.cast::<SiftEntRoutePartRecC>()),
            &*(b.cast::<SiftEntRoutePartRecC>()),
        )
    };
    crate::f2a_cube_ffi::ord_i32(
        x.entity_id
            .cmp(&y.entity_id)
            .then_with(|| x.home.cmp(&y.home))
            .then_with(|| x.part_gen.cmp(&y.part_gen)),
    )
}

/// FFI entrypoint for `sift_homes_init`.
///
/// # Safety
/// `s`, `mcxt`, and `budget` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_homes_init(
    s: *mut SiftHomeSetC,
    mcxt: *mut HostMemCtx,
    budget: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates runs buffer in `mcxt`.
    let runs = unsafe {
        palloc_in(
            mcxt,
            size_of::<SiftEntHomeC>() << SIFT_GRANULE_ROW_BITS,
            false,
        )
    }
    .cast::<SiftEntHomeC>();
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    sr.runs = runs;
    // SAFETY: initializes embedded `SiftScopeSort`.
    unsafe { sift_f2a_scsort_init_route(sr.parts.as_mut_ptr().cast::<c_void>(), mcxt, budget, err) }
}

/// FFI entrypoint for `sift_homes_runs`.
///
/// # Safety
/// `s`, `src`, `h`, and `caller` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_homes_runs(
    s: *mut SiftHomeSetC,
    src: *const c_void,
    gidx: u32,
    h: *const SiftScopeGranHeadC,
    caller: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` and `h` are valid.
    let (sr, hr) = unsafe { (&mut *s, &*h) };
    if hr.member.has_min_max
        && hr.member.nnull == 0
        && hr.member.min == hr.member.max
        && hr.has_key_zone
        && hr.key.nnull == 0
        && hr.key.min == hr.key.max
    {
        // SAFETY: `sr.runs` has space for at least 1 entry.
        unsafe {
            *sr.runs = SiftEntHomeC {
                entity_id: hr.member.min,
                home: hr.key.min,
            };
        }
        sr.nruns = 1;
        return SiftStatus::Ok;
    }
    let mut nruns = 0u32;
    // SAFETY: calls `src->runs` inside `SIFT_HOST_TRY` in `caller` context.
    crate::try_status!(unsafe {
        sift_f2a_gran_source_runs(src, gidx, sr.runs, caller, &mut nruns, err)
    });
    sr.nruns = nruns;
    if sr.nruns > hr.nrows {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: entity runs exceed granule row count",
        );
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_homes_keep_part`.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_homes_keep_part(
    s: *mut SiftHomeSetC,
    part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `s`.
    let sr = unsafe {
        crate::f2a_cube_ffi::abi::sift_f2a_bld_phase_visit(8);
        &mut *s
    };
    for i in 0..sr.nruns {
        // SAFETY: `i < sr.nruns`.
        let r = unsafe { *sr.runs.add(i as usize) };
        let rec = SiftEntRoutePartRecC {
            entity_id: r.entity_id,
            home: r.home,
            part_gen,
        };
        // SAFETY: puts record into sort buffer via `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            sift_f2a_scsort_put(
                sr.parts.as_mut_ptr().cast::<c_void>(),
                ptr::from_ref(&rec).cast::<c_void>(),
                err,
            )
        });
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_homes_fit`.
///
/// # Safety
/// `s`, `pm`, and `fit_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_homes_fit(
    s: *const SiftHomeSetC,
    pm: *mut SiftScopePairMapC,
    ord: u32,
    fit_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    let mut fit = 0u32;
    for i in 0..sr.nruns {
        // SAFETY: `i < sr.nruns`.
        let ent = unsafe { (*sr.runs.add(i as usize)).entity_id };
        let mut it = crate::f2a_cube_ffi::empty_owners();
        // SAFETY: looks up owners of `ent`.
        crate::try_status!(unsafe { spm_owners_res(pm, ent, &mut it, err) });
        let mut has = false;
        loop {
            let mut key = 0u32;
            let mut more = false;
            // SAFETY: advances iterator.
            crate::try_status!(unsafe { spm_next_res(&mut it, &mut key, &mut more, err) });
            if !more {
                break;
            }
            if key == ord {
                has = true;
            } else {
                fit |= SIFT_HOMES_OTHER;
            }
        }
        if !has && ord != u32::MAX {
            fit |= SIFT_HOMES_LACK;
        }
    }
    // SAFETY: `fit_out` is valid.
    unsafe { *fit_out = fit };
    SiftStatus::Ok
}

fn key_index(keys: &[i64], key: i64, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    match keys.binary_search(&key) {
        Ok(idx) => Ok(idx as u32),
        Err(_) => Err(set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope route: a home that is not among the keys",
        )),
    }
}

unsafe fn write_route_body(
    out: *mut c_void,
    h: *mut SiftEntHomeC,
    n_in: u64,
    max_part_gen: u64,
    hdr_flags: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = n_in as usize;
    let slice_h = if n == 0 || h.is_null() {
        &mut [][..]
    } else {
        // SAFETY: `h` has `n` entries.
        let hs = unsafe { slice::from_raw_parts_mut(h, n) };
        hs.sort_unstable_by(home_cmp);
        let mut u = 0usize;
        for i in 0..hs.len() {
            if i == 0 || home_cmp(&hs[i - 1], &hs[i]) != Ordering::Equal {
                hs[u] = hs[i];
                u += 1;
            }
        }
        n = u;
        &mut hs[..n]
    };
    let mut keys: Vec<i64> = slice_h.iter().map(|x| x.home).collect();
    keys.sort_unstable();
    keys.dedup();
    let nkeys = keys.len();
    let mut nent = 0u64;
    let mut words = 0u64;
    let mut i = 0usize;
    while i < n {
        let mut j = i + 1;
        while j < n && slice_h[j].entity_id == slice_h[i].entity_id {
            j += 1;
        }
        nent += 1;
        if j - i > 1 {
            words += 1 + (j - i) as u64;
        }
        i = j;
    }
    if nent > u64::from(u32::MAX)
        || nkeys >= SIFT_ENT_ROUTE_MULTI as usize
        || words >= u64::from(SIFT_ENT_ROUTE_MULTI)
    {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope entity route exceeds limit",
            "Use fewer entities or keys, or disable primary-key clustering.",
        );
    }
    let hd = SiftEntRouteHeaderC {
        magic: SIFT_ENT_ROUTE_MAGIC,
        version: SIFT_ENT_ROUTE_VER,
        flags: hdr_flags,
        nentities: nent as u32,
        noverflow: words as u32,
        nhome_keys: nkeys as u32,
        nfences: (nent as u32).div_ceil(SIFT_ENT_ROUTE_FENCE),
        max_part_gen,
    };
    // SAFETY: writes header.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_pod_st(out, &hd, err) });
    if !keys.is_empty() {
        // SAFETY: writes home keys.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(
                out,
                keys.as_ptr().cast::<c_void>(),
                (keys.len() * 8) as u64,
                err,
            )
        });
    }
    let mut i = 0usize;
    let mut e = 0u64;
    while i < n {
        let mut j = i + 1;
        while j < n && slice_h[j].entity_id == slice_h[i].entity_id {
            j += 1;
        }
        if e.is_multiple_of(u64::from(SIFT_ENT_ROUTE_FENCE)) {
            let eid = slice_h[i].entity_id;
            // SAFETY: writes fence entity id.
            crate::try_status!(unsafe {
                sift_f2a_scope_write(out, ptr::from_ref(&eid).cast::<c_void>(), 8, err)
            });
        }
        i = j;
        e += 1;
    }
    i = 0;
    while i < n {
        let mut j = i + 1;
        while j < n && slice_h[j].entity_id == slice_h[i].entity_id {
            j += 1;
        }
        let eid = slice_h[i].entity_id;
        // SAFETY: writes entity id.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(out, ptr::from_ref(&eid).cast::<c_void>(), 8, err)
        });
        i = j;
    }
    let mut overflow = 0u32;
    i = 0;
    while i < n {
        let mut j = i + 1;
        while j < n && slice_h[j].entity_id == slice_h[i].entity_id {
            j += 1;
        }
        let r = if j - i == 1 {
            match key_index(&keys, slice_h[i].home, err) {
                Ok(idx) => idx,
                Err(st) => return st,
            }
        } else {
            let r = overflow | SIFT_ENT_ROUTE_MULTI;
            overflow += (1 + (j - i)) as u32;
            r
        };
        // SAFETY: writes ref word.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(out, ptr::from_ref(&r).cast::<c_void>(), 4, err)
        });
        i = j;
    }
    // SAFETY: pads to 8 bytes.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out, err) });
    i = 0;
    while i < n {
        let mut j = i + 1;
        while j < n && slice_h[j].entity_id == slice_h[i].entity_id {
            j += 1;
        }
        if j - i > 1 {
            let cnt = (j - i) as u32;
            // SAFETY: writes overflow count.
            crate::try_status!(unsafe {
                sift_f2a_scope_write(out, ptr::from_ref(&cnt).cast::<c_void>(), 4, err)
            });
            for item in &slice_h[i..j] {
                let k = match key_index(&keys, item.home, err) {
                    Ok(idx) => idx,
                    Err(st) => return st,
                };
                // SAFETY: writes overflow key ordinal.
                crate::try_status!(unsafe {
                    sift_f2a_scope_write(out, ptr::from_ref(&k).cast::<c_void>(), 4, err)
                });
            }
        }
        i = j;
    }
    // SAFETY: final 8-byte pad.
    unsafe { sift_f2a_scope_write_pad(out, err) }
}

/// FFI entrypoint for `sift_ent_route_write_stream`.
///
/// # Safety
/// `out` must be valid; `h` must be valid for `n` elements when `n > 0`.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_write_stream(
    out: *mut c_void,
    h: *mut SiftEntHomeC,
    n: u64,
    max_part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: writes route stream.
    unsafe { write_route_body(out, h, n, max_part_gen, 0, err) }
}

/// # Safety
/// `h` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ent_route_base_len(h: *const SiftEntRouteHeaderC) -> u64 {
    // SAFETY: `h` is valid.
    let hr = unsafe { &*h };
    size_of::<SiftEntRouteHeaderC>() as u64
        + 8 * (u64::from(hr.nhome_keys) + u64::from(hr.nfences) + u64::from(hr.nentities))
        + align8_u64(4 * u64::from(hr.nentities))
        + align8_u64(4 * u64::from(hr.noverflow))
}

pub(crate) unsafe fn ent_route_view_open_inner(
    s: *const SiftScopeSectionC,
    v: &mut SiftRouteViewC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if s.is_null() {
        return Ok(false);
    }
    // SAFETY: `s` is valid.
    let slen = unsafe { sift_f2a_section_len(s.cast::<c_void>()) };
    let hsz = size_of::<SiftEntRouteHeaderC>() as u64;
    if slen < hsz {
        return Ok(false);
    }
    // SAFETY: reads route header.
    let st = unsafe {
        sift_f2a_bytes_read(
            s.cast::<c_void>(),
            0,
            hsz,
            ptr::from_mut(&mut v.h).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    let known = SIFT_ENT_ROUTE_HAS_PARTS | SIFT_ENT_ROUTE_MULT | SIFT_ENT_ROUTE_EXACT;
    let expect_fences = u64::from(v.h.nentities).div_ceil(u64::from(SIFT_ENT_ROUTE_FENCE));
    if v.h.magic != SIFT_ENT_ROUTE_MAGIC
        || v.h.version != SIFT_ENT_ROUTE_VER
        || (v.h.flags & !known) != 0
        || u64::from(v.h.nfences) != expect_fences
    {
        return Ok(false);
    }
    // SAFETY: `v.h` is initialized.
    let len = unsafe { sift_ent_route_base_len(&v.h) };
    if (v.h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0 {
        let ph_sz = size_of::<SiftEntRoutePartsHdrC>() as u64;
        if len + ph_sz > slen {
            return Ok(false);
        }
        // SAFETY: reads `SiftEntRoutePartsHdrC` from section.
        let ph: SiftEntRoutePartsHdrC =
            unsafe { crate::f2a_cube_ffi::read_pod(s.cast::<c_void>(), len, err)? };
        let tail = ph_sz
            + u64::from(ph.nparts) * 8
            + u64::from(ph.nentries) * (size_of::<SiftEntRoutePartTripleC>() as u64);
        if ph.magic != SIFT_ENT_ROUTE_PARTS_MAGIC || len + align8_u64(tail) != slen {
            return Ok(false);
        }
    } else if len != slen {
        return Ok(false);
    }
    v.s = s;
    v.keys = hsz;
    v.fences = v.keys + 8 * u64::from(v.h.nhome_keys);
    v.ids = v.fences + 8 * u64::from(v.h.nfences);
    v.refs = v.ids + 8 * u64::from(v.h.nentities);
    v.over = v.refs + align8_u64(4 * u64::from(v.h.nentities));
    Ok(true)
}

/// FFI entrypoint for `sift_ent_route_view_open`.
///
/// # Safety
/// `s`, `v`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_view_open(
    s: *const SiftScopeSectionC,
    v: *mut SiftRouteViewC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `v` is valid.
    match unsafe { ent_route_view_open_inner(s, &mut *v, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_ent_route_check`.
///
/// # Safety
/// `s` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_check(
    s: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut v = SiftRouteViewC::default();
    // SAFETY: validates route view.
    match unsafe { ent_route_view_open_inner(s, &mut v, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
unsafe fn get_i64(
    s: *const SiftScopeSectionC,
    base: u64,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    // SAFETY: reads 8-byte i64.
    unsafe { crate::f2a_cube_ffi::read_pod(s.cast::<c_void>(), base + u64::from(i) * 8, err) }
}

#[inline]
unsafe fn get_u32(
    s: *const SiftScopeSectionC,
    base: u64,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: reads 4-byte u32.
    unsafe { crate::f2a_cube_ffi::read_pod(s.cast::<c_void>(), base + u64::from(i) * 4, err) }
}

pub(crate) unsafe fn route_member_inner(
    v: &SiftRouteViewC,
    at: u32,
    out: &mut SiftScopeMemberSpanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads ref word.
    let ref_w = match unsafe { get_u32(v.s, v.refs, at, err) } {
        Ok(w) => w,
        Err(st) => return st,
    };
    let mut first = v.refs / 4 + u64::from(at);
    let mut count = 1u32;
    if (ref_w & SIFT_ENT_ROUTE_MULTI) != 0 {
        let mut off = ref_w & !SIFT_ENT_ROUTE_MULTI;
        if off >= v.h.noverflow {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope route: a reference outside the overflow pool",
            );
        }
        // SAFETY: reads overflow count.
        count = match unsafe { get_u32(v.s, v.over, off, err) } {
            Ok(c) => c,
            Err(st) => return st,
        };
        off += 1;
        if count <= 1 || u64::from(off) + u64::from(count) > u64::from(v.h.noverflow) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope route: an overflow record that does not fit the pool",
            );
        }
        first = v.over / 4 + u64::from(off);
    }
    // SAFETY: reads entity id.
    let id = match unsafe { get_i64(v.s, v.ids, at, err) } {
        Ok(val) => val,
        Err(st) => return st,
    };
    *out = SiftScopeMemberSpanC {
        id,
        first,
        end: first + u64::from(count),
    };
    SiftStatus::Ok
}
