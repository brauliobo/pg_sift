//! Live C-ABI cutover for `src/col/f2/compact/digest.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_F2_FMT_2_4;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::digest::CompactLineageGran;
use sift_f2_compact::resolved_chain::{event_gran_bloom_lookup, init_gran_blooms_slice};
use sift_f2_wire::transform_log::SiftTransformState;

use crate::f2d_storage_ffi::abi::{CColIn, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, pg_alloc};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactLineageGran, CSiftCompactLineageSrc, CSiftHybClassItem, CSiftHybridCtx,
    CSiftHybridOutGran, CSiftPartSpec, CSiftRowBuf, CSiftTransformEventView, CSiftTransformState,
};
use crate::ffi_guard;
use crate::guard::opt_slice;

const SIFT_GSTATE_HASH_SEED0: u64 = 0x9E37_79B9_7F4A_7C15;
const SIFT_GSTATE_HASH_SEED1: u64 = 0xBF58_476D_1CE4_E5B9;
const SIFT_TRANSFORM_VERSION_V2: u16 = 2;
const SIFT_XFORM_F_COL_LINEAGE: u16 = 512;
const SIFT_XFORM_STATE_GRAN_FOLD: u16 = 2;
const SIFT_GSTATE_HAS_DV: u16 = 1 << 0;
const SIFT_GSTATE_HAS_DELTA: u16 = 1 << 1;
const SIFT_GSTATE_DV_SETTLED: u16 = 1 << 2;
const SIFT_GSTATE_EXACT_DIGEST: u16 = 1 << 3;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_GSTATE_NO_DV_SLICE;
use crate::f2::storage::abi::consts::COL_IN_SIZE;
use crate::f2::storage::abi::consts::SIFT_GSTATE_HDR_FOLDED;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTransformColDigest {
    pub attnum: i16,
    pub _pad: [u8; 6],
    pub hash_lo: u64,
    pub hash_hi: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGranuleState {
    pub slot: u32,
    pub flags: u16,
    pub pad0: u16,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<CTransformColDigest>() == 24);
const _: () = assert!(core::mem::size_of::<CGranuleState>() == 56);

use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_hash_bytes_ext;
use crate::r3_f2_gp_ffi::f2d_rust_hooks_b::{
    sift_f2d_meta_resolve_minor_try, sift_f2d_rowbuf_to_col_in,
};

#[inline]
unsafe fn sift_f2d_granule_state_serialize_cols_try(
    entries: *const c_void,
    nentries: u32,
    cols: *const CTransformColDigest,
    ncols: u32,
    hdr_flags: u16,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::f2d_rust_hooks_b::sift_f2d_granule_state_serialize_cols_try(
            entries,
            nentries,
            cols.cast(),
            ncols,
            hdr_flags,
            out_ptr,
            err,
        )
    }
}

use crate::r3_f2_gp_ffi::f2d_rust_hooks_f::{sift_f2d_cd_att_bit, sift_f2d_f24_ext_write_allowed};

use crate::f2d_storage_ffi::stor_pg::{sift_f2d_store_delta_attnum, sift_f2d_store_open_try};

#[inline]
fn digest_mix(h0: &mut u64, h1: &mut u64, data: *const u8, len: c_int) {
    // SAFETY: calls PG `hash_bytes_extended`.
    unsafe {
        *h0 = sift_f2d_hash_bytes_ext(data, len, *h0);
        *h1 = sift_f2d_hash_bytes_ext(data, len, *h1);
    }
}

unsafe fn digest_one_col(
    cols: *const u8,
    c: usize,
    nrows: c_int,
    attnum: i16,
) -> Option<CTransformColDigest> {
    // SAFETY: `c < ncols`, `cols` points to `SiftColIn` array.
    let col = unsafe { &*cols.cast::<CColIn>().add(c) };
    let kind = col.kind;
    if col.group1 > 0 || !col.eoff.is_null() {
        return None;
    }
    let nv = nrows.max(0) as usize;
    let tag = col.tag;
    if !tag.is_null() && nv > 0 {
        // SAFETY: `tag` holds `nv` bytes.
        if unsafe { slice::from_raw_parts(tag, nv) }
            .iter()
            .any(|&t| t != 0)
        {
            return None;
        }
    }
    let mut h0 =
        SIFT_GSTATE_HASH_SEED0 ^ (u64::from(attnum as u16).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut h1 = SIFT_GSTATE_HASH_SEED1 ^ (((nrows as u64) << 32) | (nv as u64));
    let kind_byte = kind as u8;
    digest_mix(&mut h0, &mut h1, &kind_byte, 1);

    if nv > 0 {
        let isnull = col.isnull;
        if !isnull.is_null() {
            digest_mix(&mut h0, &mut h1, isnull.cast::<u8>(), nv as c_int);
        }
        let digest_fixed8 =
            |h0: &mut u64, h1: &mut u64, ptr_v: *const u8, nv: usize| -> Option<()> {
                if ptr_v.is_null() {
                    return None;
                }
                if isnull.is_null() {
                    digest_mix(h0, h1, ptr_v, (nv * 8) as c_int);
                } else {
                    let zero = [0u8; 8];
                    for r in 0..nv {
                        // SAFETY: `r < nv`.
                        let src = if unsafe { *isnull.add(r) } {
                            zero.as_ptr()
                        } else {
                            // SAFETY: `r < nv` and `ptr_v` holds `nv * 8` bytes.
                            unsafe { ptr_v.add(r * 8) }
                        };
                        digest_mix(h0, h1, src, 8);
                    }
                }
                Some(())
            };
        if kind == (SIFT_CELL_INT as i32) {
            digest_fixed8(&mut h0, &mut h1, col.i.cast::<u8>(), nv)?;
        } else if kind == (SIFT_CELL_F8 as i32) {
            digest_fixed8(&mut h0, &mut h1, col.f.cast::<u8>(), nv)?;
        } else if kind == (SIFT_CELL_STR as i32) {
            let sv = col.s.cast::<*const u8>();
            let slen = col.slen;
            if sv.is_null() || slen.is_null() {
                return None;
            }
            for r in 0..nv {
                // SAFETY: `r < nv`.
                if !isnull.is_null() && unsafe { *isnull.add(r) } {
                    continue;
                }
                // SAFETY: `r < nv`.
                let len = unsafe { *slen.add(r) };
                digest_mix(&mut h0, &mut h1, ptr::from_ref(&len).cast::<u8>(), 4);
                // SAFETY: `r < nv`.
                let sp = unsafe { *sv.add(r) };
                if len > 0 && !sp.is_null() {
                    digest_mix(&mut h0, &mut h1, sp, len as c_int);
                }
            }
        } else {
            return None;
        }
    }
    if h0 == 0 && h1 == 0 {
        h0 = 1;
    }
    Some(CTransformColDigest {
        attnum,
        _pad: [0; 6],
        hash_lo: h0,
        hash_hi: h1,
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_col_lineage_write_allowed`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_col_lineage_write_allowed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_lineage_write_allowed(p_0: *mut c_void) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_rs_col_lineage_write_allowed(p_0, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_col_lineage_write_allowed(
    rel: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks global toggle and relation format minor version.
        if rel.is_null() || !unsafe { sift_f2d_f24_ext_write_allowed() } {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let mut minor = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: reads meta minor version under SIFT_HOST_TRY.
            unsafe { sift_f2d_meta_resolve_minor_try(rel, &mut minor, eb) }
        })?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = minor >= SIFT_F2_FMT_2_4 };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_col_digest_cols`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_col_digest_cols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_digest_cols(
    p_0: *mut c_void,
    p_1: *const u8,
    p_2: c_int,
    p_3: c_int,
) -> *mut CTransformColDigest {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_col_digest_cols(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_col_digest_cols(
    rel: *mut c_void,
    cols: *const u8,
    ncols: c_int,
    nrows: c_int,
    out_ptr: *mut *mut CTransformColDigest,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = ptr::null_mut() };
        if cols.is_null() || ncols <= 0 {
            return Ok(());
        }
        let mut store: *const c_void = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: opens F2 store under SIFT_HOST_TRY.
            unsafe { sift_f2d_store_open_try(rel, &mut store, eb) }
        })?;
        if store.is_null() {
            return Ok(());
        }
        let nc = ncols as usize;
        let mut tmp = Vec::with_capacity(nc);
        for c in 0..nc {
            // SAFETY: resolves attnum for column `c`.
            let att = unsafe { sift_f2d_store_delta_attnum(store, c as c_int) };
            // SAFETY: computes 128-bit digest for column `c`.
            let Some(d) = (unsafe { digest_one_col(cols, c, nrows, att) }) else {
                return Ok(());
            };
            tmp.push(d);
        }
        // SAFETY: allocates output digest array in CurrentMemoryContext.
        let out = unsafe {
            pg_alloc(
                ptr::null_mut(),
                nc * core::mem::size_of::<CTransformColDigest>(),
                false,
            )
        }
        .cast::<CTransformColDigest>();
        if !out.is_null() {
            // SAFETY: copies computed digests.
            unsafe {
                ptr::copy_nonoverlapping(tmp.as_ptr(), out, nc);
                *out_ptr = out;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_col_digest_rowbuf`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_col_digest_rowbuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_digest_rowbuf(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *const c_void,
) -> *mut CTransformColDigest {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_col_digest_rowbuf(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_col_digest_rowbuf(
    rel: *mut c_void,
    rb: *mut c_void,
    spec: *const c_void,
    out_ptr: *mut *mut CTransformColDigest,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = ptr::null_mut() };
        if rb.is_null() || spec.is_null() {
            return Ok(());
        }
        // SAFETY: `rb` and `spec` point to valid C structs.
        let n = unsafe { (*rb.cast::<CSiftRowBuf>()).n };
        // SAFETY: `spec` points to a valid `SiftPartSpec`.
        let ncols = unsafe { (*spec.cast::<CSiftPartSpec>()).ncols };
        if n <= 0 || ncols <= 0 {
            return Ok(());
        }
        let mut cols_buf = vec![0u8; (ncols as usize) * COL_IN_SIZE];
        let mut rcols: *const u8 = ptr::null();
        // SAFETY: fills `SiftColIn` array from `SiftRowBuf`.
        unsafe { sift_f2d_rowbuf_to_col_in(rb, cols_buf.as_mut_ptr(), spec, &mut rcols) };
        crate::guard::host_try(|eb| {
            // SAFETY: delegates to `sift_rs_col_digest_cols`.
            unsafe { sift_rs_col_digest_cols(rel, rcols, ncols, n, out_ptr, eb) }
        })?;
        Ok(())
    })
}

/// # Safety
/// `hx`, `items`, and `out` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_match_col_lineage(
    hx: *const c_void,
    items: *const u8,
    total: u32,
    epoch_id: i64,
    out: *mut u8,
    ng: u32,
) {
    // SAFETY: `hx` points to a valid `SiftHybridCtx`.
    let hxr = unsafe { &*hx.cast::<CSiftHybridCtx>() };
    let draft = hxr.draft;
    let spec = hxr.spec;
    // SAFETY: `spec` points to a valid `SiftPartSpec`.
    let nc = unsafe { (*spec).ncols };
    if draft.is_null() || nc <= 0 || ng == 0 || total == 0 {
        return;
    }
    let kb = usize::from(hxr.km_spec_key_bytes);
    let tot = total as usize;
    let mut used = vec![false; tot];
    let items_p = items.cast::<CSiftHybClassItem>();
    let out_p = out.cast::<CSiftHybridOutGran>();
    for g in 0..(ng as usize) {
        // SAFETY: `g < ng`.
        let og = unsafe { &mut *out_p.add(g) };
        let dd = og
            .out_col_digests
            .cast::<CTransformColDigest>()
            .cast_const();
        let gnrows = og.gd.nrows;
        if og.is_pass || dd.is_null() || gnrows == 0 {
            continue;
        }
        let has_src = og.has_lineage_src;
        let mut matched: isize = -1;
        let item_ok = |i: usize| -> Option<&CSiftHybClassItem> {
            // SAFETY: `i < total`.
            let it = unsafe { &*items_p.add(i) };
            (it.rewrite && !it.src_col_digests.is_null() && it.src_nrows == u32::from(gnrows))
                .then_some(it)
        };
        if has_src {
            let (sp, sg) = (og.src_part, og.src_g);
            for (i, &u) in used.iter().enumerate() {
                if u {
                    continue;
                }
                let Some(it) = item_ok(i) else {
                    continue;
                };
                if it.p == sp && it.g == sg {
                    matched = i as isize;
                    break;
                }
            }
        } else {
            let olo = &og.key_lo[..kb];
            let ohi = &og.key_hi[..kb];
            for (i, &u) in used.iter().enumerate() {
                if u {
                    continue;
                }
                let Some(it) = item_ok(i) else {
                    continue;
                };
                if it.epoch_id != epoch_id {
                    continue;
                }
                if kb > 0 && (&it.lo[..kb] > ohi || olo > &it.hi[..kb]) {
                    continue;
                }
                if matched >= 0 {
                    matched = -2;
                    break;
                }
                matched = i as isize;
            }
        }
        if matched < 0 {
            continue;
        }
        let m_idx = matched as usize;
        // SAFETY: `m_idx < total`.
        let it = unsafe { &*items_p.add(m_idx) };
        let sd = it
            .src_col_digests
            .cast::<CTransformColDigest>()
            .cast_const();
        let mut diff_bloom = 0u64;
        let mut same_cols = 0usize;
        for c in 0..(nc as usize) {
            // SAFETY: `c < nc`.
            let sdc = unsafe { *sd.add(c) };
            // SAFETY: `c < nc`.
            let ddc = unsafe { *dd.add(c) };
            if sdc.attnum != ddc.attnum || sdc.hash_lo != ddc.hash_lo || sdc.hash_hi != ddc.hash_hi
            {
                // SAFETY: computes column delta attribute bloom bit.
                diff_bloom |= unsafe { sift_f2d_cd_att_bit(ddc.attnum) };
            } else {
                same_cols += 1;
            }
        }
        if same_cols > 0 && (!has_src || diff_bloom != 0) {
            used[m_idx] = true;
            og.has_col_lineage = true;
            og.src_part = it.p;
            og.src_g = it.g;
            og.col_diff_bloom = diff_bloom;
        }
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_xform_build_folded_gs`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_xform_build_folded_gs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xform_build_folded_gs(
    p_0: *const c_void,
    p_1: u32,
    p_2: *const u8,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_rs_xform_build_folded_gs(p_0, p_1, p_2, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_rs_xform_build_folded_gs(
    ev: *const c_void,
    nsrcs: u32,
    srcs: *const u8,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = ptr::null_mut() };
        if ev.is_null() {
            return Ok(());
        }
        // SAFETY: `ev` points to a valid `SiftTransformEventView`.
        let evr = unsafe { &*ev.cast::<CSiftTransformEventView>() };
        let ver = evr.hdr.version;
        let hflags = evr.hdr.flags;
        let nstates = evr.hdr.nstates;
        if ver < SIFT_TRANSFORM_VERSION_V2
            || (hflags & SIFT_XFORM_F_COL_LINEAGE) == 0
            || nstates == 0
        {
            return Ok(());
        }
        let srcs_p = srcs.cast::<CSiftCompactLineageSrc>();
        let mut src_base = Vec::with_capacity(nsrcs as usize);
        let mut base = 0u32;
        for i in 0..(nsrcs as usize) {
            src_base.push(base);
            // SAFETY: `i < nsrcs`.
            base += unsafe { (*srcs_p.add(i)).ngranules };
        }
        let states = evr.states;
        let cdigs = evr.col_digests.cast::<CTransformColDigest>();
        let ncdigs = u64::from(evr.ncol_digests);

        let mut entries: Vec<CGranuleState> = Vec::new();
        let mut cols_buf: Vec<CTransformColDigest> = Vec::new();
        for i in 0..(nstates as usize) {
            // SAFETY: `i < nstates`.
            let st = unsafe { &*states.add(i) };
            if (st.flags & u32::from(SIFT_XFORM_STATE_GRAN_FOLD)) == 0 {
                continue;
            }
            let sidx = st.src_idx;
            let gran = st.granule;
            if sidx >= nsrcs {
                continue;
            }
            // SAFETY: `sidx < nsrcs`.
            let sng = unsafe { (*srcs_p.add(sidx as usize)).ngranules };
            if gran >= sng {
                continue;
            }
            let dhi = st.delta_hash_hi;
            let col_off = (dhi & 0xFFFF_FFFF) as u32;
            let col_count = (dhi >> 32) as u32;
            if col_count == 0 || u64::from(col_off) + u64::from(col_count) > ncdigs {
                continue;
            }
            let out_off = cols_buf.len() as u32;
            for c in 0..(col_count as usize) {
                // SAFETY: `col_off + c < ncdigs`.
                cols_buf.push(unsafe { *cdigs.add((col_off as usize) + c) });
            }
            let dv_gen = st.dv_gen;
            entries.push(CGranuleState {
                slot: src_base[sidx as usize] + gran,
                flags: SIFT_GSTATE_HAS_DELTA
                    | SIFT_GSTATE_EXACT_DIGEST
                    | if dv_gen != 0 {
                        SIFT_GSTATE_HAS_DV | SIFT_GSTATE_DV_SETTLED
                    } else {
                        0
                    },
                pad0: 0,
                dv_gen,
                delta_cut: st.delta_cut,
                hash_lo: st.delta_hash_lo,
                hash_hi: dhi,
                ndead: st.ndead,
                dv_slice: SIFT_GSTATE_NO_DV_SLICE,
                col_off: out_off,
                col_count,
            });
        }
        if entries.is_empty() {
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: serializes granule state section under SIFT_HOST_TRY.
            unsafe {
                sift_f2d_granule_state_serialize_cols_try(
                    entries.as_ptr().cast::<c_void>(),
                    entries.len() as u32,
                    cols_buf.as_ptr(),
                    cols_buf.len() as u32,
                    SIFT_GSTATE_HDR_FOLDED,
                    out_ptr,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// # Safety
/// `ptr` holds `n` entries for as long as the slice is used.
unsafe fn states_slice<'a>(ptr: *const CSiftTransformState, n: u32) -> &'a [SiftTransformState] {
    // SAFETY: `CSiftTransformState` and the wire `SiftTransformState` share one `repr(C)` layout.
    unsafe { opt_slice(ptr.cast::<SiftTransformState>(), n as usize) }
}

const _: () = assert!(size_of::<CSiftTransformState>() == size_of::<SiftTransformState>());
const _: () = assert!(size_of::<CSiftCompactLineageGran>() == size_of::<CompactLineageGran>());

/// # Safety
/// `ev` is null or valid `SiftTransformEventView`; `found_out` is nullable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xform_event_gran_bloom(
    ev: *const c_void,
    src_idx: u32,
    src_granule: u32,
    found_out: *mut bool,
) -> u64 {
    let (bloom, found) = if let Some(evr) =
        // SAFETY: `ev` is null or valid `SiftTransformEventView`.
        unsafe { ev.cast::<CSiftTransformEventView>().as_ref() }
    {
        // SAFETY: the view holds `nstates` states while `ev` is borrowed.
        let states = unsafe { states_slice(evr.states, evr.hdr.nstates) };
        event_gran_bloom_lookup(evr.hdr.version, evr.hdr.flags, states, src_idx, src_granule)
    } else {
        (0, false)
    };
    if !found_out.is_null() {
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = found };
    }
    bloom
}

/// # Safety
/// `ev` and `gmap` are nullable/valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xform_init_gran_blooms(
    ev: *const c_void,
    gmap: *mut u8,
    ng: u32,
) -> *mut u64 {
    if ev.is_null() || gmap.is_null() || ng == 0 {
        return ptr::null_mut();
    }
    // SAFETY: `ev` points to a valid `SiftTransformEventView`.
    let evr = unsafe { &*ev.cast::<CSiftTransformEventView>() };
    // SAFETY: the view holds `nstates` states while `ev` is borrowed.
    let states = unsafe { states_slice(evr.states, evr.hdr.nstates) };
    // SAFETY: `gmap` holds `ng` entries of the `repr(C)` layout `CompactLineageGran` shares.
    let gmap_rs =
        unsafe { slice::from_raw_parts_mut(gmap.cast::<CompactLineageGran>(), ng as usize) };
    let Some(blooms_vec) = init_gran_blooms_slice(evr.hdr.version, evr.hdr.flags, states, gmap_rs)
    else {
        return ptr::null_mut();
    };
    // SAFETY: allocates zeroed blooms array in CurrentMemoryContext.
    let blooms = unsafe { pg_alloc(ptr::null_mut(), blooms_vec.len() * 8, true) }.cast::<u64>();
    if !blooms.is_null() {
        // SAFETY: `blooms` holds `blooms_vec.len()` writable `u64`s.
        unsafe { ptr::copy_nonoverlapping(blooms_vec.as_ptr(), blooms, blooms_vec.len()) };
    }
    blooms
}
