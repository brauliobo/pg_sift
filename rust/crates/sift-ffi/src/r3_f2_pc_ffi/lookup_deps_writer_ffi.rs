//! Direct Rust orchestration replacing `src/col/f2/lookup/deps_write.c` and
//! `sift_deps_replay_refs`, backed by `#![forbid(unsafe_code)]`
//! `sift-f2-part::lookup_deps_writer`.

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut sift_abi::HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
use crate::f2c_preagg_derived_ffi::lookup_cache_rs::sift_derived_cache_entity;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::pg::{BLCKSZ, PG_MAX_ALLOC_SIZE};
use sift_f2_derived::lookup::{
    SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF,
    SIFT_LDEP_HDR_REFS_POOLED, make_lookup_spec,
};
use sift_f2_derived::rdep::{
    SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};
use sift_f2_part::lookup_deps_writer::{
    DepsSlot, DepsWriterEngine, GranDepsSummary, SlotAppendData, SrcStringPool,
};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::derived::{
    SiftDepsRefIter, SiftDepsRefRec, sift_deps_ref_iter_init, sift_deps_ref_iter_next,
};
use crate::f2_derived_compact_ffi::{host_alloc_bytes, host_free_ptr};
use crate::f2_part_l0_ffi::rdep::{
    SiftRdepBuilder, sift_rdep_add_composite, sift_rdep_add_hash, sift_rdep_add_i64,
    sift_rdep_builder_finish,
};
use crate::f2c_preagg_derived_ffi::lookup_deps::{
    SiftDerivedGranDeps, SiftDerivedListPart, SiftGranDepsBuf, SiftLookupDepsSlot,
    sift_gran_deps_add_fk, sift_gran_deps_add_map, sift_gran_deps_finish, sift_map_key_hash,
};
#[cfg(feature = "testing")]
use crate::f2c_preagg_derived_ffi::sift_preagg_refresh_stats;
use crate::f2c_preagg_derived_ffi::{f2c_phase_visit, sift_format_version};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput;

use super::lookup_raw_map::CDerivedListHdr;

const SEC_LOOKUP_DEPS: u16 = 0x021B;
const SIFT_DERIVED_LIST_DEPS: u16 = 4;
const VARINT_PUT_VISIT: c_int = 35;

/// C-ABI mirror of PostgreSQL `MemoryContextCallback` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct PgMcxtCallback {
    func: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    next: *mut c_void,
}

const _: () = assert!(size_of::<PgMcxtCallback>() == 24);

/// Opaque PG-context-owned handle replacing `struct SiftLookupDepsWriter` in `deps_write.c`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftLookupDepsWriter {
    cb: PgMcxtCallback,
    n_out: u16,
    spool: *mut c_void,
    spool_pos: u64,
    rs: *mut DepsWriterEngine,
}

/// C-ABI mirror of `SiftDerivedStr` prefix (`src/col/f2/lookup/cache.h`).
#[repr(C)]
struct DerivedStrHdr {
    len: u32,
    hash: u32,
}

unsafe extern "C" {

    fn MemoryContextRegisterResetCallback(cx: *mut c_void, cb: *mut PgMcxtCallback);
}

use crate::core_runtime::spool_ffi::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind,
    sift_spool_seek, sift_spool_write,
};

unsafe extern "C" fn deps_writer_mcxt_reset(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` is a `SiftLookupDepsWriter` registered in `sift_deps_writer_begin`.
    let w = unsafe { &mut *arg.cast::<SiftLookupDepsWriter>() };
    if !w.rs.is_null() {
        // SAFETY: `w.rs` was created via `Box::into_raw`.
        unsafe { drop(Box::from_raw(w.rs)) };
        w.rs = ptr::null_mut();
    }
}

fn slot_to_rs(s: &SiftLookupDepsSlot) -> DepsSlot {
    DepsSlot {
        fk_min: s.fk_min,
        fk_max: s.fk_max,
        fk_bloom: s.fk_bloom,
        map_bloom: s.map_bloom,
        nfks: s.nfks,
        nmaps: s.nmaps,
        fk_off: s.fk_off,
        map_off: s.map_off,
        refs_off: s.refs_off,
        refs_len: s.refs_len,
        fk_codec: s.fk_codec,
        map_codec: s.map_codec,
        flags: s.flags,
    }
}

fn visit_varint_puts(w: &mut DepsWriterEngine) {
    for _ in 0..w.take_varint_puts() {
        f2c_phase_visit(VARINT_PUT_VISIT);
    }
}

/// Reads a source string pool from C pointers.
///
/// # Safety
/// When `src_pooled` and `!offs.is_null()`, `offs` has `nstrings + 1` elements and `bytes` covers the last offset.
unsafe fn read_src_pool<'a>(
    src_pooled: bool,
    nstrings: u32,
    offs: *const u32,
    bytes: *const c_char,
) -> SrcStringPool<'a> {
    if src_pooled && !offs.is_null() {
        // SAFETY: caller guarantees `offs` holds `nstrings + 1` elements and `bytes` covers `blen`.
        let o = unsafe { opt_slice(offs, (nstrings as usize) + 1) };
        let blen = o.last().copied().unwrap_or(0) as usize;
        // SAFETY: `bytes` holds `blen` readable bytes.
        let b = unsafe { opt_slice(bytes.cast::<u8>(), blen) };
        SrcStringPool {
            nstrings,
            offs: o,
            bytes: b,
        }
    } else {
        SrcStringPool {
            nstrings,
            offs: &[],
            bytes: &[],
        }
    }
}

/// Writes `bytes` into `spool` after copying out of Rust memory so no live `Vec` exists across PG spool I/O.
///
/// # Safety
/// `spool` must be a valid `SiftSpool`.
unsafe fn spool_write_vec(spool: *mut c_void, bytes: Vec<u8>) {
    if bytes.is_empty() {
        return;
    }
    let len = bytes.len();
    // SAFETY: allocates in host memory context under `SIFT_HOST_TRY`.
    let tmp = unsafe { host_alloc_bytes(len, false) };
    if tmp.is_null() {
        return;
    }
    // SAFETY: `tmp` has `len` writable bytes; `bytes` is dropped before `sift_spool_write`.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), tmp, len) };
    drop(bytes);
    // SAFETY: zero live Rust `Drop` locals; `sift_spool_write` may raise via PG.
    unsafe {
        sift_spool_write(spool, tmp.cast(), len);
        host_free_ptr(tmp.cast());
    }
}

/// Emits a `SlotAppendData` into the writer spool and optional `SiftRdepBuilder` without live `Drop` locals across PG I/O.
///
/// # Safety
/// `w` must be valid; `rdep` is null or initialized.
unsafe fn emit_slot_append(
    w: *mut SiftLookupDepsWriter,
    rdep: *mut SiftRdepBuilder,
    spec64: u64,
    dst_g: u32,
    app: SlotAppendData,
) {
    let SlotAppendData {
        spool_bytes,
        rdep_fks,
        rdep_maps,
    } = app;
    // Emit RDEP entries first while `spool_bytes` can be moved cleanly after.
    if !rdep.is_null() {
        for &fk in &rdep_fks {
            // SAFETY: `rdep` is valid and `sift_rdep_add_i64` uses `sift_host_alloc` (never longjmps).
            unsafe { sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, fk, dst_g) };
        }
        for &mh in &rdep_maps {
            // SAFETY: `rdep` is valid and `sift_rdep_add_hash` never longjmps.
            unsafe { sift_rdep_add_hash(rdep, SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, mh, dst_g) };
        }
    }
    drop(rdep_fks);
    drop(rdep_maps);
    // SAFETY: `w` is valid; zero live `Drop` locals remain after `spool_write_vec` copies out.
    let spool = unsafe { (*w).spool };
    // SAFETY: `spool` is valid.
    unsafe { spool_write_vec(spool, spool_bytes) };
}

/// Replays serialized lookup ref records for one granule into `gbuf` and optional `rdep`.
///
/// # Safety
/// `src`, `refs_ptr[..refs_len]`, and `gbuf` must be valid.
unsafe fn deps_replay_refs(
    src: *const SiftDerivedListPart,
    refs_ptr: *const c_char,
    refs_len: u32,
    cache: *mut c_void,
    spec_sig: u32,
    rdep: *mut SiftRdepBuilder,
    dst_slot: u32,
    gbuf: *mut SiftGranDepsBuf,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DEPS_REPLAY_REFS,
    );
    // SAFETY: caller guarantees valid `src`.
    let sr = unsafe { &*src };
    let pooled = !sr.deps_v2_hdr.is_null()
        // SAFETY: `sr.deps_v2_hdr` is non-null.
        && (unsafe { (*sr.deps_v2_hdr).flags } & SIFT_LDEP_HDR_REFS_POOLED) != 0;
    let spec64 = if !rdep.is_null() {
        make_lookup_spec(
            sr.hdr.lk_attr_attnum,
            sr.hdr.lk_key_attnum[0],
            sr.hdr.lk_key_attnum[1],
        )
    } else {
        0
    };
    let n_out = u16::from_le_bytes([sr.hdr.pad_mid[102], sr.hdr.pad_mid[103]]);
    let mut it = MaybeUninit::<SiftDepsRefIter>::zeroed();
    let mut rec = MaybeUninit::<SiftDepsRefRec>::zeroed();
    let mut corrupt = false;
    // SAFETY: zero live `Drop` locals; initializes ref iterator over `refs_ptr[..refs_len]`.
    unsafe {
        sift_deps_ref_iter_init(
            it.as_mut_ptr(),
            refs_ptr,
            refs_len,
            pooled,
            n_out,
            sr.deps_pool_nstrings,
            sr.deps_pool_offs,
            sr.deps_pool_bytes,
        );
        while sift_deps_ref_iter_next(it.as_mut_ptr(), rec.as_mut_ptr(), &mut corrupt) {
            let r = rec.assume_init_ref();
            let mut attr: *const DerivedStrHdr = ptr::null();
            sift_gran_deps_add_fk(gbuf, r.fk);
            if !rdep.is_null() {
                sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, r.fk, dst_slot);
            }
            if !cache.is_null()
                && sift_derived_cache_entity(cache, r.fk, (&raw mut attr).cast())
                && !attr.is_null()
            {
                let attr_len = (*attr).len;
                let attr_data = attr.add(1).cast::<c_char>();
                let kl0 = if r.key[0].is_null() { 0 } else { r.key_len[0] };
                let kl1 = if r.key[1].is_null() { 0 } else { r.key_len[1] };
                let mh =
                    sift_map_key_hash(spec_sig, attr_data, attr_len, r.key[0], kl0, r.key[1], kl1);
                sift_gran_deps_add_map(gbuf, mh as i64);
                if !rdep.is_null() {
                    sift_rdep_add_composite(
                        rdep,
                        SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                        spec64,
                        mh,
                        attr_data,
                        attr_len,
                        r.key[0],
                        kl0,
                        r.key[1],
                        kl1,
                        dst_slot,
                    );
                }
            }
        }
    }
    !corrupt
}

/// Allocates a streaming `SEC_LOOKUP_DEPS` writer (`sift_deps_writer_begin`).
///
/// # Safety
/// `h` must point to a valid `CDerivedListHdr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_begin(
    ng: u32,
    h: *const CDerivedListHdr,
    mem_budget: u64,
) -> *mut SiftLookupDepsWriter {
    // SAFETY: zero live `Drop` locals before PG allocation / spool creation.
    unsafe {
        let w = host_alloc_bytes(size_of::<SiftLookupDepsWriter>(), true)
            .cast::<SiftLookupDepsWriter>();
        let mem_cap = (2u64 << 20).min((mem_budget / 4).max((BLCKSZ as u64) * 8));
        let hr = &*h;
        let spec = make_lookup_spec(hr.lk_attr_attnum, hr.lk_key_attnum[0], hr.lk_key_attnum[1]);
        (*w).n_out = hr.n_out;
        (*w).spool = sift_spool_budget(mem_cap as usize);
        let pooled = sift_format_version >= c_int::from(SIFT_F2_FMT_2_4);
        let eng = Box::new(DepsWriterEngine::new(
            ng,
            hr.n_out,
            pooled,
            spec,
            PG_MAX_ALLOC_SIZE as u64,
        ));
        (*w).rs = Box::into_raw(eng);
        (*w).cb = PgMcxtCallback {
            func: Some(deps_writer_mcxt_reset),
            arg: w.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(sift_f2c_current_mem_ctx().cast(), &raw mut (*w).cb);
        w
    }
}

/// Returns maximum allowed bytes for a `SiftLookupDepsWriter`.
///
/// # Safety
/// `w` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_max_bytes(w: *const SiftLookupDepsWriter) -> u64 {
    if w.is_null() {
        return 0;
    }
    // SAFETY: `w` is non-null and `rs` is null or live `DepsWriterEngine`.
    let rs = unsafe { (*w).rs };
    if rs.is_null() {
        0
    } else {
        // SAFETY: `rs` is a live `DepsWriterEngine`.
        unsafe { (*rs).max_bytes }
    }
}

/// Returns bytes currently used by a `SiftLookupDepsWriter`.
///
/// # Safety
/// `w` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_used_bytes(w: *const SiftLookupDepsWriter) -> u64 {
    if w.is_null() {
        return 0;
    }
    // SAFETY: `w` is valid.
    let (spool, rs) = unsafe { ((*w).spool, (*w).rs) };
    if spool.is_null() || rs.is_null() {
        return 0;
    }
    // SAFETY: `spool` and `rs` are valid.
    let sp_len = unsafe { sift_spool_len(spool) };
    // SAFETY: `rs` is a live `DepsWriterEngine`.
    unsafe { (*rs).used_bytes(sp_len) }
}

/// Marks slot `g` as candidate-only.
///
/// # Safety
/// `w` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_mark_candidate(w: *mut SiftLookupDepsWriter, g: u32) {
    if w.is_null() {
        return;
    }
    // SAFETY: `w` is valid.
    let rs = unsafe { (*w).rs };
    if !rs.is_null() {
        // SAFETY: `rs` is a live `DepsWriterEngine`.
        unsafe { (*rs).mark_candidate(g) };
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn deps_writer_add_impl(
    w: *mut SiftLookupDepsWriter,
    g: u32,
    gd: *const SiftDerivedGranDeps,
    fks: *const i64,
    maps: *const i64,
    refs_data: *const c_char,
    refs_len: u32,
    src_pooled: bool,
    src_n_out: u16,
    src_pool_nstrings: u32,
    src_pool_offs: *const u32,
    src_pool_bytes: *const c_char,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DEPS_ENCODE_REFS,
    );
    if w.is_null() || gd.is_null() {
        return;
    }
    // SAFETY: `w` is valid.
    let (spool, rs) = unsafe { ((*w).spool, (*w).rs) };
    if rs.is_null() {
        return;
    }
    // SAFETY: `spool` is valid.
    let sp_len = unsafe { sift_spool_len(spool) };
    let bytes = {
        // SAFETY: `rs`, `gd`, `fks`, `maps`, `refs_data`, and `src_pool_*` are valid per contract.
        let (eng, gdc) = unsafe { (&mut *rs, &*gd) };
        // SAFETY: slice lengths match `gdc.n_fks`, `gdc.n_maps`, `refs_len`.
        let fks_sl = unsafe { opt_slice(fks, gdc.n_fks as usize) };
        // SAFETY: `maps` covers `gdc.n_maps` entries.
        let maps_sl = unsafe { opt_slice(maps, gdc.n_maps as usize) };
        // SAFETY: `refs_data` covers `refs_len` bytes.
        let refs_sl = unsafe { opt_slice(refs_data.cast::<u8>(), refs_len as usize) };
        // SAFETY: source pool pointers match `src_pool_nstrings`.
        let src_pool =
            unsafe { read_src_pool(src_pooled, src_pool_nstrings, src_pool_offs, src_pool_bytes) };
        let out = eng.add_granule(
            g,
            sp_len,
            GranDepsSummary {
                fk_min: gdc.fk_min,
                fk_max: gdc.fk_max,
                fk_bloom: gdc.fk_bloom,
                map_bloom: gdc.map_bloom,
                n_fks: gdc.n_fks,
                n_maps: gdc.n_maps,
            },
            fks_sl,
            maps_sl,
            refs_sl,
            src_pooled,
            src_n_out,
            src_pool,
        );
        visit_varint_puts(eng);
        out
    };
    // SAFETY: `spool` is valid; `bytes` is copied out and dropped before `sift_spool_write`.
    unsafe { spool_write_vec(spool, bytes) };
}

/// Appends one granule's dependencies and ref stream (`sift_deps_writer_add`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_add(
    w: *mut SiftLookupDepsWriter,
    g: u32,
    gd: *const SiftDerivedGranDeps,
    fks: *const i64,
    maps: *const i64,
    refs_data: *const c_char,
    refs_len: u32,
) {
    let n_out = if w.is_null() {
        1
    } else {
        // SAFETY: `w` is non-null.
        unsafe { (*w).n_out }
    };
    // SAFETY: delegates to `deps_writer_add_impl`.
    unsafe {
        deps_writer_add_impl(
            w,
            g,
            gd,
            fks,
            maps,
            refs_data,
            refs_len,
            false,
            n_out,
            0,
            ptr::null(),
            ptr::null(),
        );
    }
}

/// Copies or replays one granule's dependency slot from `src[src_g]` into `w[dst_g]`.
///
/// # Safety
/// All pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_copy_slot(
    w: *mut SiftLookupDepsWriter,
    dst_g: u32,
    src: *const SiftDerivedListPart,
    src_g: u32,
    cache: *mut c_void,
    spec_sig: u32,
    rdep: *mut SiftRdepBuilder,
    recompute_routes: bool,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DEPS_COPY_SLOT,
    );
    if w.is_null() {
        return true;
    }
    // SAFETY: `w` is valid.
    let (spool, rs) = unsafe { ((*w).spool, (*w).rs) };
    if rs.is_null() {
        return true;
    }
    // SAFETY: checks whether source granule is dependent.
    if !unsafe {
        crate::f2c_preagg_derived_ffi::lookup_read_api::sift_derived_list_granule_dependent(
            src, src_g,
        )
    } {
        // SAFETY: `rs` is a live `DepsWriterEngine`.
        unsafe { (*rs).mark_bypass(dst_g) };
        return true;
    }
    // SAFETY: `src` is valid.
    let sr = unsafe { &*src };
    let src_n_out = u16::from_le_bytes([sr.hdr.pad_mid[102], sr.hdr.pad_mid[103]]);
    let spec64 = if !rdep.is_null() {
        make_lookup_spec(
            sr.hdr.lk_attr_attnum,
            sr.hdr.lk_key_attnum[0],
            sr.hdr.lk_key_attnum[1],
        )
    } else {
        0
    };
    if !recompute_routes && !sr.deps_v2_slots.is_null() {
        // SAFETY: `src_g` is in range of `sr.deps_v2_slots`.
        let s = unsafe { &*sr.deps_v2_slots.add(src_g as usize) };
        let fk_ok = s.fk_codec == SIFT_LDEP_CODEC_NONE
            || s.fk_codec == SIFT_LDEP_CODEC_FIXED64
            || s.fk_codec == SIFT_LDEP_CODEC_PACKED_OFF;
        let map_ok = s.map_codec == SIFT_LDEP_CODEC_NONE || s.map_codec == SIFT_LDEP_CODEC_FIXED64;
        if fk_ok && map_ok {
            let src_pooled = !sr.deps_v2_hdr.is_null()
                // SAFETY: `sr.deps_v2_hdr` is non-null.
                && (unsafe { (*sr.deps_v2_hdr).flags } & SIFT_LDEP_HDR_REFS_POOLED) != 0;
            // SAFETY: `spool` is valid.
            let sp_len = unsafe { sift_spool_len(spool) };
            let app = {
                // SAFETY: `rs`, `sr.deps_v2_data`, and source pool are valid.
                let eng = unsafe { &mut *rs };
                // SAFETY: `deps_v2_data` covers `deps_v2_len` bytes.
                let data_sl = unsafe { opt_slice(sr.deps_v2_data, sr.deps_v2_len as usize) };
                // SAFETY: source pool pointers match `deps_pool_nstrings`.
                let src_pool = unsafe {
                    read_src_pool(
                        src_pooled,
                        sr.deps_pool_nstrings,
                        sr.deps_pool_offs,
                        sr.deps_pool_bytes,
                    )
                };
                let app = eng.copy_v2_slot(
                    dst_g,
                    sp_len,
                    slot_to_rs(s),
                    data_sl,
                    src_pooled,
                    src_n_out,
                    src_pool,
                    !rdep.is_null(),
                );
                visit_varint_puts(eng);
                app
            };
            // SAFETY: emits to spool and rdep.
            unsafe { emit_slot_append(w, rdep, spec64, dst_g, app) };
            return true;
        }
    }

    let (refs_ptr, refs_len): (*const c_char, u32) = if !sr.deps_v2_slots.is_null() {
        // SAFETY: `src_g` is in range of `sr.deps_v2_slots`.
        let s = unsafe { &*sr.deps_v2_slots.add(src_g as usize) };
        if s.refs_len == 0 {
            // SAFETY: `rs` is valid.
            unsafe { (*rs).mark_candidate(dst_g) };
            return true;
        }
        // SAFETY: `s.refs_off` lies within `sr.deps_v2_data`.
        (
            unsafe { sr.deps_v2_data.add(s.refs_off as usize).cast() },
            s.refs_len,
        )
    } else if !sr.refs.is_null() && (sr.hdr.flags & SIFT_DERIVED_LIST_DEPS) != 0 {
        // SAFETY: `src_g` is in range of `sr.refs`.
        let span = unsafe { *sr.refs.add(src_g as usize) };
        if (span.len as usize) < size_of::<SiftDerivedGranDeps>() {
            // SAFETY: `rs` is valid.
            unsafe { (*rs).mark_candidate(dst_g) };
            return true;
        }
        // SAFETY: `span.off` lies within `sr.ref_data`.
        let base = unsafe { sr.ref_data.add(span.off as usize) };
        if !recompute_routes {
            // SAFETY: `spool` is valid.
            let sp_len = unsafe { sift_spool_len(spool) };
            let app = {
                // SAFETY: `rs` and `base[..span.len]` are valid.
                let eng = unsafe { &mut *rs };
                // SAFETY: `base` covers `span.len` bytes.
                let span_sl = unsafe { opt_slice(base, span.len as usize) };
                let app = eng.copy_v1_slot(dst_g, sp_len, span_sl, src_n_out, !rdep.is_null());
                visit_varint_puts(eng);
                app
            };
            // SAFETY: emits to spool and rdep.
            unsafe { emit_slot_append(w, rdep, spec64, dst_g, app) };
            return true;
        }
        let mut old_gd = SiftDerivedGranDeps::default();
        // SAFETY: `base` holds at least `size_of::<SiftDerivedGranDeps>()` readable bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                base,
                (&raw mut old_gd).cast::<u8>(),
                size_of::<SiftDerivedGranDeps>(),
            );
        }
        let prefix = (size_of::<SiftDerivedGranDeps>() as u64)
            + (u64::from(old_gd.n_fks) + u64::from(old_gd.n_maps)) * 8;
        if prefix >= u64::from(span.len) {
            // SAFETY: `rs` is valid.
            unsafe { (*rs).mark_candidate(dst_g) };
            return true;
        }
        // SAFETY: `prefix < span.len`.
        (
            unsafe { base.add(prefix as usize).cast() },
            span.len - (prefix as u32),
        )
    } else {
        // SAFETY: `rs` is valid.
        unsafe { (*rs).mark_candidate(dst_g) };
        return true;
    };

    let mut gbuf = SiftGranDepsBuf {
        fks: ptr::null_mut(),
        n_fks: 0,
        cap_fks: 0,
        maps: ptr::null_mut(),
        n_maps: 0,
        cap_maps: 0,
    };
    let mut deps_hdr = SiftDerivedGranDeps::default();
    // SAFETY: zero live `Drop` locals; replays refs and encodes into writer.
    unsafe {
        if deps_replay_refs(
            src, refs_ptr, refs_len, cache, spec_sig, rdep, dst_g, &mut gbuf,
        ) {
            let src_pooled = !sr.deps_v2_slots.is_null()
                && !sr.deps_v2_hdr.is_null()
                && ((*sr.deps_v2_hdr).flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
            let _ = sift_gran_deps_finish(&mut gbuf, &mut deps_hdr);
            deps_writer_add_impl(
                w,
                dst_g,
                &deps_hdr,
                gbuf.fks,
                gbuf.maps,
                refs_ptr,
                refs_len,
                src_pooled,
                src_n_out,
                if src_pooled { sr.deps_pool_nstrings } else { 0 },
                if src_pooled {
                    sr.deps_pool_offs
                } else {
                    ptr::null()
                },
                if src_pooled {
                    sr.deps_pool_bytes
                } else {
                    ptr::null()
                },
            );
        } else {
            (*rs).mark_candidate(dst_g);
        }
        if !gbuf.fks.is_null() {
            sift_host_free(gbuf.fks.cast());
        }
        if !gbuf.maps.is_null() {
            sift_host_free(gbuf.maps.cast());
        }
    }
    true
}

unsafe extern "C" fn deps_writer_fill(arg: *mut c_void, off: u64, n: u64, out: *mut c_char) {
    // SAFETY: `arg` is a live `SiftLookupDepsWriter`; `out` holds `n` writable bytes.
    let w = unsafe { &mut *arg.cast::<SiftLookupDepsWriter>() };
    // SAFETY: `w.rs` is live and `out` holds `n` bytes.
    let (written, sp_off, rem) = unsafe {
        let eng = &*w.rs;
        let dst = opt_slice_mut(out.cast::<u8>(), n as usize);
        eng.fill_prefix(off, dst)
    };
    if rem > 0 {
        // SAFETY: zero live `Drop` locals; reads remaining bytes from PG spool.
        unsafe {
            if sp_off != w.spool_pos {
                sift_spool_seek(w.spool, sp_off);
            }
            sift_spool_read(w.spool, out.add(written).cast(), rem);
            w.spool_pos = sp_off + (rem as u64);
        }
    }
}

/// Finalizes `SEC_LOOKUP_DEPS` into `sec_out` (materialized <= 4 MiB, else streaming fill).
///
/// # Safety
/// `w`, `sec_out`, and optional `rdep`/`has_refs_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_finish(
    w: *mut SiftLookupDepsWriter,
    ng: u32,
    rdep: *mut SiftRdepBuilder,
    sec_out: *mut CSecInput,
    has_refs_out: *mut bool,
) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DEPS_SEC_SERIALIZE,
    );
    // SAFETY: initializes output slots.
    unsafe {
        sec_out.write(CSecInput::default());
        if !has_refs_out.is_null() {
            has_refs_out.write(false);
        }
    }
    if w.is_null() || ng == 0 {
        return;
    }
    // SAFETY: `w` is valid.
    let (spool, rs) = unsafe { ((*w).spool, (*w).rs) };
    if rs.is_null() {
        return;
    }
    // SAFETY: `spool` is valid.
    let sp_len = unsafe { sift_spool_len(spool) };
    let (pool_wire, cands) = {
        // SAFETY: `rs` is a live `DepsWriterEngine`.
        let eng = unsafe { &mut *rs };
        (eng.take_pool_wire(ng, sp_len), eng.candidate_granules(ng))
    };
    if !rdep.is_null() {
        for &cg in &cands {
            // SAFETY: `rdep` is valid and `sift_rdep_add_i64` never longjmps.
            unsafe { sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, cg) };
        }
    }
    drop(cands);
    // SAFETY: copies out `pool_wire` and drops `Vec` before `sift_spool_write`.
    unsafe { spool_write_vec(spool, pool_wire) };

    // SAFETY: zero live `Drop` locals from here on.
    unsafe {
        let data_bytes = sift_spool_len(spool);
        let mut rdep_len = 0u64;
        let rdep_buf = if !rdep.is_null() {
            let p = sift_rdep_builder_finish(rdep, ng, &mut rdep_len);
            if !p.is_null() {
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.rdep_parts_written += 1;
                }
            }
            p
        } else {
            ptr::null_mut()
        };
        let plan = (*rs).finalize(ng, data_bytes, rdep_len);
        if !rdep_buf.is_null() {
            const ZEROS: [u8; 8] = [0u8; 8];
            if plan.rdep_pad > 0 {
                sift_spool_write(spool, ZEROS.as_ptr().cast(), plan.rdep_pad);
            }
            sift_spool_write(spool, rdep_buf, rdep_len as usize);
            sift_host_free(rdep_buf);
        }
        sift_spool_rewind(spool);
        (*w).spool_pos = 0;
        if plan.total_len <= (4u64 << 20) {
            let buf = host_alloc_bytes(plan.total_len as usize, false);
            deps_writer_fill(w.cast(), 0, plan.total_len, buf.cast());
            sift_deps_writer_close(w);
            sec_out.write(CSecInput {
                tag: SEC_LOOKUP_DEPS,
                data: buf.cast(),
                len: plan.total_len,
                ..CSecInput::default()
            });
        } else {
            sec_out.write(CSecInput {
                tag: SEC_LOOKUP_DEPS,
                len: plan.total_len,
                fill: Some(deps_writer_fill),
                fill_arg: w.cast(),
                ..CSecInput::default()
            });
        }
        if !has_refs_out.is_null() {
            has_refs_out.write(plan.any_refs);
        }
    }
}

/// Returns whether the finalized writer carries an RDEP section.
///
/// # Safety
/// `w` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_has_rdep(w: *const SiftLookupDepsWriter) -> bool {
    if w.is_null() {
        return false;
    }
    // SAFETY: `w` is valid.
    let rs = unsafe { (*w).rs };
    if rs.is_null() {
        false
    } else {
        // SAFETY: `rs` is a live `DepsWriterEngine`.
        unsafe { (*rs).has_rdep }
    }
}

/// Releases `DepsWriterEngine` and closes its spool.
///
/// # Safety
/// `w` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_writer_close(w: *mut SiftLookupDepsWriter) {
    if w.is_null() {
        return;
    }
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    if !wr.rs.is_null() {
        // SAFETY: `wr.rs` was created via `Box::into_raw`.
        unsafe { drop(Box::from_raw(wr.rs)) };
        wr.rs = ptr::null_mut();
    }
    if !wr.spool.is_null() {
        let sp = wr.spool;
        wr.spool = ptr::null_mut();
        // SAFETY: closes PG spool with zero live `Drop` locals.
        unsafe { sift_spool_close(sp) };
    }
}
