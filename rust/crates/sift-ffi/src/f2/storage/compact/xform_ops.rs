//! FFI bridge for `sift-f2-compact::xform_ops` backing
//! `src/col/f2/compact/{transform_resolve,transform_log_gc}.c`.

use crate::f2d_storage_ffi::compact_visit;
use core::ffi::c_void;
use core::ptr;
use sift_f2_compact::visit::CompactVisit;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::digest::{CompactLineageHdr, CompactLineageSrc};
const CLNG_HDR_BYTES: usize = 56;
const CLNG_SRC_BYTES: usize = 40;
const CLNG_GRAN_BYTES: usize = 16;
const CLNG_DICT_BYTES: usize = 16;
use sift_f2_compact::xform_ops::{
    ResolveHost, RootDirData, SIFT_LINEAGE_MAGIC, SIFT_LINEAGE_VERSION, XformEventData,
    build_scope_log_wire, check_has_folded_events, collect_preagg_corrs_bfs,
    collect_source_gens_bfs, max_seq_at_manifest_version, resolve_preagg_chain,
};
use sift_f2_compact::xform_wire::OutIdxEntry;
use sift_f2_wire::transform_log::{
    SiftTransformColDigest, SiftTransformCorrection, SiftTransformDict, SiftTransformDirEntry,
    SiftTransformPart, SiftTransformRun, SiftTransformState,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::pg_alloc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactLineageGran, CSiftCompactLineageSrc, CSiftTransformEventView,
};
use crate::f2d_storage_ffi::xform_root_cache_ffi::{
    CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
use crate::f2d_storage_ffi::{err_from_buf, invalid_err, oom_err};
use crate::ffi_guard;
use crate::guard::opt_slice;

pub use sift_abi::ffi::CSiftCompactLineageHdr;

/// C-ABI mirror of `SiftCompactLineageView` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactLineageView {
    pub hdr: CSiftCompactLineageHdr,
    pub sources: *const CSiftCompactLineageSrc,
    pub grans: *const CSiftCompactLineageGran,
    pub dicts: *const c_void,
    pub codes: *const u32,
    pub gran_att_bloom: *const u64,
    pub event_folded_gs: *mut c_void,
    pub backing: *mut c_void,
    pub legacy_join: bool,
    pub _pad: [u8; 7],
}

/// C-ABI mirror of `SiftLineageLogHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageLogHdr {
    pub magic: u32,
    pub version: u16,
    pub nevents: u16,
    pub next_seq: u64,
}

/// C-ABI mirror of `SiftLineageEventHdr` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageEventHdr {
    pub seq: u64,
    pub base_manifest_version: u64,
    pub part_id: u64,
    pub flags: u32,
    pub nold: u16,
    pub nnew: u16,
    pub nmap: u16,
    pub nfolded_del: u16,
    pub nfolded_upd: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftLineageEvent` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLineageEvent {
    pub hdr: CSiftLineageEventHdr,
    pub old_parts: *mut c_void,
    pub old_fold: *mut u64,
    pub folded_att_bloom: u64,
    pub has_folded_bloom: bool,
    pub _pad: [u8; 7],
    pub new_parts: *mut c_void,
    pub gran_map: *mut c_void,
    pub folded: *mut c_void,
}

/// C-ABI mirror of `SiftLineageLog` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLineageLog {
    pub hdr: CSiftLineageLogHdr,
    pub nevents: u32,
    pub _pad: u32,
    pub events: *mut CSiftLineageEvent,
    pub raw: *mut u8,
}

/// C-ABI mirror of `SiftTransformPreaggCorrs` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformPreaggCorrs {
    pub complete: bool,
    pub _pad0: [u8; 7],
    pub max_seq: u64,
    pub ncorrs: u32,
    pub _pad1: u32,
    pub corrs: *mut c_void,
    pub payload: *mut u8,
    pub payload_bytes: u32,
    pub _pad2: u32,
}

const _: () = assert!(core::mem::size_of::<CSiftCompactLineageHdr>() == 56);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageView>() == 120);
const _: () = assert!(core::mem::size_of::<CSiftLineageLogHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftLineageEventHdr>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftLineageEvent>() == 96);
const _: () = assert!(core::mem::size_of::<CSiftLineageLog>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftTransformPreaggCorrs>() == 48);

unsafe extern "C" {
    pub(crate) fn sift_f2_pg_xform_read_root_try(
        rel: *mut c_void,
        rv_out: *mut CSiftTransformRootView,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2_pg_xform_root_free(rv: *mut CSiftTransformRootView);
    pub(crate) fn sift_f2_pg_ledger_has_src_try(
        prev: *const c_void,
        src_gen: u64,
        has_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub(crate) fn sift_f2_pg_xform_visit(tag: core::ffi::c_int);
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_u64set_add_try(
    set: *mut c_void,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (unsafe {
        crate::f2::storage::compact::exec_core::xform_lineage_api::sift_f2_pg_u64set_add_try(
            set,
            val,
            err.cast(),
        )
    }) as SiftStatus
}

/// Copies a slice into freshly `pg_alloc`'d memory (returns null for empty slice).
///
/// # Safety
/// Must be called on a PG backend thread with an active memory context.
pub(crate) unsafe fn pg_dup_slice<T: Copy>(src: &[T]) -> Result<*mut T, SiftError> {
    if src.is_empty() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: same contract as this function.
    unsafe { pg_dup_array(src) }
}

/// [`pg_dup_slice`] for an array whose C owner frees it unconditionally: allocated even when empty.
///
/// # Safety
/// Must be called on a PG backend thread with an active memory context.
pub(crate) unsafe fn pg_dup_array<T: Copy>(src: &[T]) -> Result<*mut T, SiftError> {
    // SAFETY: allocates in caller's PG MemoryContext.
    let dst = unsafe { pg_alloc(ptr::null_mut(), core::mem::size_of_val(src), false) }.cast::<T>();
    if dst.is_null() {
        return Err(oom_err());
    }
    // SAFETY: `dst` has space for `src.len()` elements of `T`.
    unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
    Ok(dst)
}

/// Helper: returns `base.add(off)` when `cnt > 0`, else null.
#[inline]
pub(crate) unsafe fn opt_off_ptr<T>(base: *const u8, off: usize, cnt: u32) -> *const T {
    if cnt > 0 {
        // SAFETY: caller validated `off` lies within backing buffer.
        unsafe { base.add(off).cast() }
    } else {
        ptr::null()
    }
}

/// Shared C<->Rust converters for `TransformDirEntry`, `OutIdxEntry`, and `CompactLineageSrc`.
#[inline]
pub(crate) fn c_dir_to_rust(e: &CSiftTransformDirEntry) -> SiftTransformDirEntry {
    SiftTransformDirEntry {
        seq: e.seq,
        event_gen: e.event_gen,
        header_blk: e.header_blk,
        flags: e.flags,
        manifest_after: e.manifest_after,
    }
}

#[inline]
pub(crate) fn rust_dir_to_c(e: &SiftTransformDirEntry) -> CSiftTransformDirEntry {
    CSiftTransformDirEntry {
        seq: e.seq,
        event_gen: e.event_gen,
        header_blk: e.header_blk,
        flags: e.flags,
        manifest_after: e.manifest_after,
    }
}

#[inline]
pub(crate) fn c_out_to_rust(o: &CSiftTransformOutEntry) -> OutIdxEntry {
    OutIdxEntry {
        out_gen: o.out_gen,
        dir_idx: o.dir_idx,
        dst_idx: o.dst_idx,
    }
}

#[inline]
pub(crate) fn rust_out_to_c(o: &OutIdxEntry) -> CSiftTransformOutEntry {
    CSiftTransformOutEntry {
        out_gen: o.out_gen,
        dir_idx: o.dir_idx,
        dst_idx: o.dst_idx,
    }
}

#[inline]
pub(crate) fn rust_src_to_c(s: &CompactLineageSrc) -> CSiftCompactLineageSrc {
    CSiftCompactLineageSrc {
        src_gen: s.src_gen,
        dv_gen: s.dv_gen,
        live_rows: s.live_rows,
        ndead: s.ndead,
        ngranules: s.ngranules,
        flags: s.flags,
        reserved: s.reserved,
    }
}

#[inline]
pub(crate) fn c_src_to_rust(s: &CSiftCompactLineageSrc) -> CompactLineageSrc {
    CompactLineageSrc {
        src_gen: s.src_gen,
        dv_gen: s.dv_gen,
        live_rows: s.live_rows,
        ndead: s.ndead,
        ngranules: s.ngranules,
        flags: s.flags,
        reserved: s.reserved,
    }
}

/// Shared `sift_w14_xform_read_event_try` wrapper used by both `xform_ops_ffi` and `xform_gc_ffi`.
pub(crate) fn read_xform_event_via_c(
    rel: *mut c_void,
    entry: &SiftTransformDirEntry,
    load_corrs: bool,
) -> Result<Option<XformEventData>, SiftError> {
    let ce = rust_dir_to_c(entry);
    // SAFETY: zero-initialized C view struct.
    let mut ev: CSiftTransformEventView = unsafe { core::mem::zeroed() };
    let mut ok = false;
    let mut eb = SiftErrBuf::default();
    // SAFETY: direct Rust-to-Rust call to `sift_rs_xform_read_event_full`.
    let st = unsafe {
        crate::f2d_storage_ffi::xform_batch_ffi::sift_rs_xform_read_event_full(
            rel, &ce, load_corrs, &mut ev, &mut ok, &mut eb,
        )
    };
    PgResolveHost::take_event(st, ok, &eb, &mut ev)
}

#[inline]
pub(crate) fn to_c_clng_hdr(h: CompactLineageHdr) -> CSiftCompactLineageHdr {
    CSiftCompactLineageHdr {
        magic: h.magic,
        version: h.version,
        reserved: h.reserved,
        flags: h.flags,
        nsources: h.nsources,
        ngranules: h.ngranules,
        ndicts: h.ndicts,
        ncodes: h.ncodes,
        pad: h.pad,
        folded_att_bloom: h.folded_att_bloom,
        folded_delta_gen: h.folded_delta_gen,
        out_nrows: h.out_nrows,
    }
}

unsafe fn root_view_to_owned(rv: &CSiftTransformRootView) -> Result<RootDirData, SiftError> {
    // SAFETY: `rv.dir` holds `rv.dir_hdr.ndir` entries.
    let cdir = unsafe { opt_slice(rv.dir, rv.dir_hdr.ndir as usize) };
    // SAFETY: `rv.out_idx` holds `rv.dir_hdr.nout_idx` entries.
    let cout = unsafe { opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize) };
    Ok(RootDirData {
        next_seq: rv.root.next_seq,
        retired_seq: rv.dir_hdr.retired_seq,
        dir: cdir
            .iter()
            .map(|e| SiftTransformDirEntry {
                seq: e.seq,
                event_gen: e.event_gen,
                header_blk: e.header_blk,
                flags: e.flags,
                manifest_after: e.manifest_after,
            })
            .collect(),
        out_idx: cout
            .iter()
            .map(|o| OutIdxEntry {
                out_gen: o.out_gen,
                dir_idx: o.dir_idx,
                dst_idx: o.dst_idx,
            })
            .collect(),
    })
}

unsafe fn event_view_to_owned(ev: &CSiftTransformEventView) -> Result<XformEventData, SiftError> {
    // SAFETY: slice pointers and lengths come from validated `SiftTransformEventView`.
    let srcs = unsafe { opt_slice(ev.srcs.cast::<SiftTransformPart>(), ev.hdr.nsrc as usize) };
    // SAFETY: validated view array.
    let outs = unsafe { opt_slice(ev.outs.cast::<SiftTransformPart>(), ev.hdr.nout as usize) };
    // SAFETY: validated view array.
    let runs = unsafe { opt_slice(ev.runs.cast::<SiftTransformRun>(), ev.hdr.nruns as usize) };
    // SAFETY: validated view array.
    let states = unsafe {
        opt_slice(
            ev.states.cast::<SiftTransformState>(),
            ev.hdr.nstates as usize,
        )
    };
    // SAFETY: validated view array.
    let dicts = unsafe { opt_slice(ev.dicts.cast::<SiftTransformDict>(), ev.hdr.ndicts as usize) };
    // SAFETY: validated view array.
    let codes = unsafe { opt_slice(ev.codes, ev.hdr.ncodes as usize) };
    // SAFETY: validated view array.
    let col_digests = unsafe {
        opt_slice(
            ev.col_digests.cast::<SiftTransformColDigest>(),
            ev.ncol_digests as usize,
        )
    };
    let (corrs, corr_payload) = if !ev.corrs.is_null() {
        // SAFETY: validated corrs array.
        let cs = unsafe {
            opt_slice(
                ev.corrs.cast::<SiftTransformCorrection>(),
                ev.hdr.ncorrections as usize,
            )
        };
        // SAFETY: validated corr_payload slice.
        let cp = unsafe { opt_slice(ev.corr_payload, ev.corr_payload_bytes as usize) };
        (cs.to_vec(), cp.to_vec())
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(XformEventData {
        version: ev.hdr.version,
        flags: ev.hdr.flags,
        seq: ev.hdr.seq,
        manifest_before: ev.hdr.manifest_before,
        manifest_after: ev.hdr.manifest_after,
        part_id: ev.hdr.part_id,
        ncorrections: ev.hdr.ncorrections,
        srcs: srcs.to_vec(),
        outs: outs.to_vec(),
        runs: runs.to_vec(),
        states: states.to_vec(),
        dicts: dicts.to_vec(),
        codes: codes.to_vec(),
        col_digests: col_digests.to_vec(),
        corrs,
        corr_payload,
    })
}

struct PgResolveHost {
    rel: *mut c_void,
    part: *const c_void,
    prev: *const c_void,
}

impl PgResolveHost {
    fn take_event(
        st: SiftStatus,
        ok: bool,
        eb: &SiftErrBuf,
        ev: &mut CSiftTransformEventView,
    ) -> Result<Option<XformEventData>, SiftError> {
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, eb));
        }
        if !ok {
            return Ok(None);
        }
        // SAFETY: `ev` populated by C trampoline; freed immediately after copy.
        let res = unsafe { event_view_to_owned(ev) };
        // SAFETY: frees `ev`'s C allocations via direct Rust call.
        unsafe { crate::f2d_storage_ffi::xform_batch_ffi::sift_transform_event_free(ev) };
        res.map(Some)
    }
}

impl ResolveHost for PgResolveHost {
    fn visit(&mut self, visit: CompactVisit) {
        compact_visit(visit);
    }

    fn read_cached_part_event(
        &mut self,
        part_gen: u64,
        header_blk: u32,
    ) -> Result<Option<XformEventData>, SiftError> {
        // SAFETY: zero-initialized C view struct.
        let mut ev: CSiftTransformEventView = unsafe { core::mem::zeroed() };
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: direct Rust-to-Rust call to `sift_rs_xform_read_cached_part_ev`.
        let st = unsafe {
            crate::f2d_storage_ffi::xform_batch_ffi::sift_rs_xform_read_cached_part_ev(
                self.rel, part_gen, header_blk, &mut ev, &mut ok, &mut eb,
            )
        };
        Self::take_event(st, ok, &eb, &mut ev)
    }

    fn read_root(&mut self) -> Result<Option<RootDirData>, SiftError> {
        // SAFETY: zero-initialized C view struct.
        let mut rv: CSiftTransformRootView = unsafe { core::mem::zeroed() };
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: calls `SIFT_HOST_TRY`-wrapped C leaf primitive.
        let st = unsafe { sift_f2_pg_xform_read_root_try(self.rel, &mut rv, &mut ok, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if !ok {
            return Ok(None);
        }
        // SAFETY: `rv` populated by C trampoline; freed immediately after copy.
        let res = unsafe { root_view_to_owned(&rv) };
        // SAFETY: releases pin/backing of `rv`.
        unsafe { sift_f2_pg_xform_root_free(&mut rv) };
        res.map(Some)
    }

    fn read_event(
        &mut self,
        entry: &SiftTransformDirEntry,
        load_corrs: bool,
    ) -> Result<Option<XformEventData>, SiftError> {
        read_xform_event_via_c(self.rel, entry, load_corrs)
    }

    fn read_part_event(&mut self) -> Result<Option<XformEventData>, SiftError> {
        if self.part.is_null() {
            return Ok(None);
        }
        // SAFETY: zero-initialized C view struct.
        let mut ev: CSiftTransformEventView = unsafe { core::mem::zeroed() };
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: direct Rust-to-Rust call to `sift_rs_xform_read_part_ev`.
        let st = unsafe {
            crate::f2d_storage_ffi::xform_batch_ffi::sift_rs_xform_read_part_ev(
                self.rel,
                self.part.cast(),
                &mut ev,
                &mut ok,
                &mut eb,
            )
        };
        Self::take_event(st, ok, &eb, &mut ev)
    }

    fn ledger_has_src(&mut self, src_gen: u64) -> Result<bool, SiftError> {
        if self.prev.is_null() {
            return Ok(true);
        }
        let mut has = false;
        let mut eb = SiftErrBuf::default();
        // SAFETY: calls `SIFT_HOST_TRY`-wrapped C leaf primitive.
        let st = unsafe { sift_f2_pg_ledger_has_src_try(self.prev, src_gen, &mut has, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(has)
    }
}

/// Full multi-hop preagg lineage resolution (`resolve_preagg_core`).
///
/// # Safety
/// `out_view` and `ok_out` must be writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_xform_resolve_preagg(
    base_rel: *mut c_void,
    part_gen: u64,
    header_blk: u32,
    ngranules: u32,
    nrows: u64,
    part: *const c_void,
    previous: *const c_void,
    out_view: *mut CSiftCompactLineageView,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_view.is_null() || ok_out.is_null() {
            return Err(invalid_err("null resolve_preagg arg"));
        }
        // SAFETY: `ok_out` is non-null.
        unsafe { *ok_out = false };
        let mut host = PgResolveHost {
            rel: base_rel,
            part,
            prev: previous,
        };
        let Some(res) = resolve_preagg_chain(
            &mut host,
            part_gen,
            header_blk,
            ngranules,
            nrows,
            !part.is_null(),
            !previous.is_null(),
        )?
        else {
            return Ok(());
        };

        let mut folded_gs: *mut c_void = ptr::null_mut();
        if !res.initial_event.states.is_empty() && !res.initial_event.col_digests.is_empty() {
            // SAFETY: zero-initialized C view struct populated with slices into `res.initial_event`.
            let mut ev_c: CSiftTransformEventView = unsafe { core::mem::zeroed() };
            ev_c.hdr.version = res.initial_event.version;
            ev_c.hdr.flags = res.initial_event.flags;
            ev_c.hdr.nsrc = res.initial_event.srcs.len() as u32;
            ev_c.hdr.nstates = res.initial_event.states.len() as u32;
            ev_c.hdr.ncol_digests = res.initial_event.col_digests.len() as u32;
            ev_c.states = res.initial_event.states.as_ptr().cast();
            ev_c.col_digests = res.initial_event.col_digests.as_ptr().cast();
            ev_c.ncol_digests = res.initial_event.col_digests.len() as u32;
            let c_srcs: Vec<CSiftCompactLineageSrc> =
                res.initial_srcs.iter().map(rust_src_to_c).collect();
            let mut eb = SiftErrBuf::default();
            // SAFETY: direct Rust-to-Rust call to `sift_rs_xform_build_folded_gs`.
            let st = unsafe {
                crate::f2d_storage_ffi::compact_digest_ffi::sift_rs_xform_build_folded_gs(
                    (&raw const ev_c).cast(),
                    c_srcs.len() as u32,
                    c_srcs.as_ptr().cast(),
                    &mut folded_gs,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }

        // SAFETY: copies packed wire buffer into PG MemoryContext.
        let raw = unsafe { pg_dup_slice(&res.backing)? };
        let h = res.hdr;
        let srcs_off = CLNG_HDR_BYTES;
        let grans_off = srcs_off + (h.nsources as usize) * CLNG_SRC_BYTES;
        let dicts_off = grans_off + (h.ngranules as usize) * CLNG_GRAN_BYTES;
        let codes_off = dicts_off + (h.ndicts as usize) * CLNG_DICT_BYTES;
        // SAFETY: offsets come from `ResolvedChainState::pack_wire`.
        unsafe {
            *out_view = CSiftCompactLineageView {
                hdr: to_c_clng_hdr(h),
                sources: opt_off_ptr(raw, srcs_off, h.nsources),
                grans: opt_off_ptr(raw, grans_off, h.ngranules),
                dicts: opt_off_ptr(raw, dicts_off, h.ndicts),
                codes: opt_off_ptr(raw, codes_off, h.ncodes),
                gran_att_bloom: opt_off_ptr(raw, res.bloom_off, u32::from(res.bloom_off > 0)),
                event_folded_gs: folded_gs,
                backing: raw.cast(),
                legacy_join: false,
                _pad: [0; 7],
            };
            *ok_out = true;
        }
        Ok(())
    })
}

/// Collects ancestor source generations via BFS (`sift_transform_source_gens`).
///
/// # Safety
/// `ok_out` must be writable.
pub unsafe extern "C" fn sift_rs_xform_source_gens(
    base_rel: *mut c_void,
    part: *const c_void,
    part_gen: u64,
    gens_set: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ok_out.is_null() {
            return Err(invalid_err("null source_gens ok_out"));
        }
        // SAFETY: `ok_out` is non-null.
        unsafe { *ok_out = false };
        let mut host = PgResolveHost {
            rel: base_rel,
            part,
            prev: ptr::null(),
        };
        let Some(gens) = collect_source_gens_bfs(&mut host, part_gen)? else {
            return Ok(());
        };
        for g in gens {
            let mut eb = SiftErrBuf::default();
            // SAFETY: adds `g` to caller's `SiftU64Set`.
            let st = unsafe { sift_f2_pg_u64set_add_try(gens_set, g, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: `ok_out` is non-null.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Converts the transform log into a `SiftLineageLog` (`sift_transform_to_scope_log`).
///
/// # Safety
/// `log_out` and `ok_out` must be writable.
pub unsafe extern "C" fn sift_rs_xform_to_scope_log(
    rel: *mut c_void,
    log_out: *mut CSiftLineageLog,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validate output pointers via `as_mut()`.
        let (Some(lo), Some(ok)) = (unsafe { log_out.as_mut() }, unsafe { ok_out.as_mut() }) else {
            return Err(invalid_err("null to_scope_log arg"));
        };
        // SAFETY: zero-initializes caller's `SiftLineageLog`.
        *lo = unsafe { core::mem::zeroed() };
        *ok = false;
        let mut host = PgResolveHost {
            rel,
            part: ptr::null(),
            prev: ptr::null(),
        };
        let Some(built) = build_scope_log_wire(&mut host)? else {
            return Ok(());
        };
        let ndir = built.events.len() as u32;
        // SAFETY: copies packed raw buffer into PG MemoryContext.
        let raw_ptr = unsafe { pg_dup_slice(&built.raw)? };
        let evs_ptr = if ndir > 0 {
            let bytes = (ndir as usize) * core::mem::size_of::<CSiftLineageEvent>();
            // SAFETY: allocates `ndir` `SiftLineageEvent` structs in PG MemoryContext.
            let p = unsafe { pg_alloc(ptr::null_mut(), bytes, false) }.cast::<CSiftLineageEvent>();
            if p.is_null() {
                return Err(oom_err());
            }
            for (i, m) in built.events.iter().enumerate() {
                // SAFETY: `raw_ptr` has length `built.raw.len()`, offsets were built inside it.
                let ev = unsafe {
                    CSiftLineageEvent {
                        hdr: CSiftLineageEventHdr {
                            seq: m.seq,
                            base_manifest_version: m.base_manifest_version,
                            part_id: m.part_id,
                            flags: m.flags,
                            nold: m.nold,
                            nnew: m.nnew,
                            nmap: m.nmap,
                            nfolded_del: 0,
                            nfolded_upd: 0,
                            pad: 0,
                        },
                        old_parts: opt_off_ptr::<c_void>(raw_ptr, m.old_off, u32::from(m.nold))
                            .cast_mut(),
                        old_fold: opt_off_ptr::<u64>(raw_ptr, m.fold_off, u32::from(m.nold))
                            .cast_mut(),
                        folded_att_bloom: m.folded_att_bloom,
                        has_folded_bloom: m.has_folded_bloom,
                        _pad: [0; 7],
                        new_parts: opt_off_ptr::<c_void>(raw_ptr, m.new_off, u32::from(m.nnew))
                            .cast_mut(),
                        gran_map: opt_off_ptr::<c_void>(raw_ptr, m.map_off, u32::from(m.nmap))
                            .cast_mut(),
                        folded: ptr::null_mut(),
                    }
                };
                // SAFETY: `i < ndir`.
                unsafe { *p.add(i) = ev };
            }
            p
        } else {
            ptr::null_mut()
        };
        // SAFETY: `log_out` and `ok_out` are non-null.
        unsafe {
            *log_out = CSiftLineageLog {
                hdr: CSiftLineageLogHdr {
                    magic: SIFT_LINEAGE_MAGIC,
                    version: SIFT_LINEAGE_VERSION,
                    nevents: ndir.min(u32::from(u16::MAX)) as u16,
                    next_seq: built.next_seq,
                },
                nevents: ndir,
                _pad: 0,
                events: evs_ptr,
                raw: raw_ptr,
            };
            *ok_out = true;
        }
        Ok(())
    })
}

/// Checks if any retired generation has folded deletes/deltas (`sift_transform_has_folded`).
/// Checks whether any event folded rows/deltas for `retired`.
///
/// # Safety
/// `retired` holds `nretired` entries; `folded_out` is writable.
pub unsafe extern "C" fn sift_rs_xform_has_folded(
    rel: *mut c_void,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows_inout: *mut u64,
    folded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if folded_out.is_null() {
            return Err(invalid_err("null folded_out"));
        }
        // SAFETY: `retired` holds `nretired` entries.
        let ret_slice = unsafe { opt_slice(retired, nretired as usize) };
        let mut host = PgResolveHost {
            rel,
            part: ptr::null(),
            prev: ptr::null(),
        };
        let (folded, add_rows) =
            check_has_folded_events(&mut host, ret_slice, deltas_only, !rows_inout.is_null())?;
        // SAFETY: `folded_out` is non-null; `rows_inout` checked non-null.
        unsafe {
            *folded_out = folded;
            if !rows_inout.is_null() {
                *rows_inout = (*rows_inout).wrapping_add(add_rows);
            }
        }
        Ok(())
    })
}

/// Collects preagg corrections via BFS (`sift_transform_read_preagg_corrs`).
///
/// # Safety
/// `out` and `ok_out` must be writable.
pub unsafe extern "C" fn sift_rs_xform_read_preagg_corrs(
    base_rel: *mut c_void,
    part_gen: u64,
    previous: *const c_void,
    out: *mut CSiftTransformPreaggCorrs,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() || ok_out.is_null() {
            return Err(invalid_err("null read_preagg_corrs arg"));
        }
        // SAFETY: zero-initializes caller output struct.
        unsafe {
            *out = core::mem::zeroed();
            *ok_out = false;
        }
        let mut host = PgResolveHost {
            rel: base_rel,
            part: ptr::null(),
            prev: previous,
        };
        let Some(res) = collect_preagg_corrs_bfs(&mut host, part_gen, !previous.is_null())? else {
            return Ok(());
        };
        // SAFETY: allocates copies in caller PG MemoryContext.
        let corrs_ptr = unsafe { pg_dup_slice(&res.corrs)? };
        // SAFETY: allocates copy in caller PG MemoryContext.
        let pay_ptr = unsafe { pg_dup_slice(&res.payload)? };
        // SAFETY: `out` and `ok_out` are non-null.
        unsafe {
            *out = CSiftTransformPreaggCorrs {
                complete: res.complete,
                _pad0: [0; 7],
                max_seq: res.max_seq,
                ncorrs: res.corrs.len() as u32,
                _pad1: 0,
                corrs: corrs_ptr.cast(),
                payload: pay_ptr,
                payload_bytes: res.payload.len() as u32,
                _pad2: 0,
            };
            *ok_out = true;
        }
        Ok(())
    })
}

/// Computes `sift_transform_max_seq_at_version`.
///
/// # Safety
/// `dir` holds `ndir` entries; `seq_out` is writable.
pub(crate) unsafe extern "C" fn sift_rs_xform_max_seq_at_ver(
    dir: *const CSiftTransformDirEntry,
    ndir: u32,
    max_manifest_version: u64,
    seq_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if seq_out.is_null() {
            return Err(invalid_err("null seq_out"));
        }
        // SAFETY: `dir` holds `ndir` entries.
        let entries: Vec<SiftTransformDirEntry> = unsafe { opt_slice(dir, ndir as usize) }
            .iter()
            .map(c_dir_to_rust)
            .collect();
        // SAFETY: `seq_out` is non-null.
        unsafe { *seq_out = max_seq_at_manifest_version(&entries, max_manifest_version) };
        Ok(())
    })
}
