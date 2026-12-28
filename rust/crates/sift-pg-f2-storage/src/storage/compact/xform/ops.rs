use crate::f2::storage::common::compact_visit;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_compact::digest::{CompactLineageHdr, CompactLineageSrc};
use sift_f2_compact::visit::CompactVisit;
use sift_pg_base::zero::FromZeros;
const CLNG_HDR_BYTES: usize = 56;
const CLNG_SRC_BYTES: usize = 40;
const CLNG_GRAN_BYTES: usize = 16;
const CLNG_DICT_BYTES: usize = 16;
use crate::f2::storage::abi::base::pg_alloc;
use crate::f2::storage::abi::structs::{CSiftCompactLineageSrc, CSiftTransformEventView};
use crate::f2::storage::common::{err_from_buf, invalid_err, oom_err};
/// C-ABI mirror of `SiftCompactLineageView` (120 bytes).
pub use crate::f2::storage::compact::lineage::CSiftCompactLineageView;
use crate::f2::storage::compact::xform::root_cache::{
    CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
use crate::guard::opt_slice;
pub use sift_abi::ffi::CSiftCompactLineageHdr;
use sift_f2_compact::xform::{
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
pub use crate::host::CSiftLineageEvent;
/// C-ABI mirror of `SiftLineageLog` (40 bytes).
pub use crate::host::CSiftLineageLog;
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
sift_pg_base::from_zeros!(CSiftTransformPreaggCorrs);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageHdr>() == 56);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageView>() == 120);
const _: () = assert!(core::mem::size_of::<CSiftLineageLogHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftLineageEventHdr>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftLineageEvent>() == 96);
const _: () = assert!(core::mem::size_of::<CSiftLineageLog>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftTransformPreaggCorrs>() == 48);
unsafe extern "C" {
    pub(crate) fn sift_f2_pg_xform_read_root_try(
        rel: *mut HostRel,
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
        crate::f2::storage::compact::runner::xform_lineage_api::sift_f2_pg_u64set_add_try(
            set, val, err,
        )
    }) as SiftStatus
}
pub(crate) fn pg_dup_slice<T: Copy>(src: &[T]) -> Result<*mut T, SiftError> {
    if src.is_empty() {
        return Ok(ptr::null_mut());
    }
    pg_dup_array(src)
}
pub(crate) fn pg_dup_array<T: Copy>(src: &[T]) -> Result<*mut T, SiftError> {
    unsafe {
        let dst = pg_alloc(ptr::null_mut(), core::mem::size_of_val(src), false).cast::<T>();
        if dst.is_null() {
            return Err(oom_err());
        }
        sift_pg_base::guard::write_slice(dst, src.as_ref());
        Ok(dst)
    }
}
#[inline]
pub(crate) unsafe fn opt_off_ptr<T>(base: *const u8, off: usize, cnt: u32) -> *const T {
    if cnt > 0 {
        unsafe { base.add(off).cast() }
    } else {
        ptr::null()
    }
}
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
pub(crate) use crate::f2::storage::compact::lineage::to_src_rs as c_src_to_rust;
pub(crate) fn read_xform_event_via_c(
    rel: *mut HostRel,
    entry: &SiftTransformDirEntry,
    load_corrs: bool,
) -> Result<Option<XformEventData>, SiftError> {
    unsafe {
        let ce = rust_dir_to_c(entry);
        let mut ev = CSiftTransformEventView::default();
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        let st = crate::f2::storage::compact::xform::batch::sift_rs_xform_read_event_full(
            rel, &ce, load_corrs, &mut ev, &mut ok, &mut eb,
        );
        PgResolveHost::take_event(st, ok, &eb, &mut ev)
    }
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
fn root_view_to_owned(rv: &CSiftTransformRootView) -> Result<RootDirData, SiftError> {
    let (cdir, cout) = unsafe {
        (
            opt_slice(rv.dir, rv.dir_hdr.ndir as usize),
            opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize),
        )
    };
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
fn event_view_to_owned(ev: &CSiftTransformEventView) -> Result<XformEventData, SiftError> {
    unsafe {
        let (srcs, outs) = (
            opt_slice(ev.srcs.cast::<SiftTransformPart>(), ev.hdr.nsrc as usize),
            opt_slice(ev.outs.cast::<SiftTransformPart>(), ev.hdr.nout as usize),
        );
        let runs = opt_slice(ev.runs.cast::<SiftTransformRun>(), ev.hdr.nruns as usize);
        let states = opt_slice(
            ev.states.cast::<SiftTransformState>(),
            ev.hdr.nstates as usize,
        );
        let (dicts, codes) = (
            opt_slice(ev.dicts.cast::<SiftTransformDict>(), ev.hdr.ndicts as usize),
            opt_slice(ev.codes, ev.hdr.ncodes as usize),
        );
        let col_digests = opt_slice(
            ev.col_digests.cast::<SiftTransformColDigest>(),
            ev.ncol_digests as usize,
        );
        let (corrs, corr_payload) = if !ev.corrs.is_null() {
            let cs = opt_slice(
                ev.corrs.cast::<SiftTransformCorrection>(),
                ev.hdr.ncorrections as usize,
            );
            let cp = opt_slice(ev.corr_payload, ev.corr_payload_bytes as usize);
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
}
struct PgResolveHost {
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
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
        let res = event_view_to_owned(ev);
        unsafe { crate::f2::storage::compact::xform::batch::sift_transform_event_free(ev) };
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
        unsafe {
            let mut ev = CSiftTransformEventView::default();
            let mut ok = false;
            let mut eb = SiftErrBuf::default();
            let st = crate::f2::storage::compact::xform::batch::sift_rs_xform_read_cached_part_ev(
                self.rel, part_gen, header_blk, &mut ev, &mut ok, &mut eb,
            );
            Self::take_event(st, ok, &eb, &mut ev)
        }
    }
    fn read_root(&mut self) -> Result<Option<RootDirData>, SiftError> {
        unsafe {
            let mut rv = CSiftTransformRootView::default();
            let mut ok = false;
            let mut eb = SiftErrBuf::default();
            let st = sift_f2_pg_xform_read_root_try(self.rel, &mut rv, &mut ok, &mut eb);
            sift_pg_base::pg::error::check_status(st, &eb)?;
            if !ok {
                return Ok(None);
            }
            let res = root_view_to_owned(&rv);
            sift_f2_pg_xform_root_free(&mut rv);
            res.map(Some)
        }
    }
    fn read_event(
        &mut self,
        entry: &SiftTransformDirEntry,
        load_corrs: bool,
    ) -> Result<Option<XformEventData>, SiftError> {
        read_xform_event_via_c(self.rel, entry, load_corrs)
    }
    fn read_part_event(&mut self) -> Result<Option<XformEventData>, SiftError> {
        unsafe {
            if self.part.is_null() {
                return Ok(None);
            }
            let mut ev = CSiftTransformEventView::default();
            let mut ok = false;
            let mut eb = SiftErrBuf::default();
            let st = crate::f2::storage::compact::xform::batch::sift_rs_xform_read_part_ev(
                self.rel, self.part, &mut ev, &mut ok, &mut eb,
            );
            Self::take_event(st, ok, &eb, &mut ev)
        }
    }
    fn ledger_has_src(&mut self, src_gen: u64) -> Result<bool, SiftError> {
        if self.prev.is_null() {
            return Ok(true);
        }
        let mut has = false;
        let mut eb = SiftErrBuf::default();
        let st = unsafe { sift_f2_pg_ledger_has_src_try(self.prev, src_gen, &mut has, &mut eb) };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(has)
    }
}
#[derive(Debug)]
pub struct SiftRsXformResolvePreaggArgs {
    pub base_rel: *mut c_void,
    pub part_gen: u64,
    pub header_blk: u32,
    pub ngranules: u32,
    pub nrows: u64,
    pub part: *const c_void,
    pub previous: *const c_void,
    pub out_view: *mut CSiftCompactLineageView,
    pub ok_out: *mut bool,
}
pub unsafe fn sift_rs_xform_resolve_preagg(
    SiftRsXformResolvePreaggArgs {
        base_rel,
        part_gen,
        header_blk,
        ngranules,
        nrows,
        part,
        previous,
        out_view,
        ok_out,
    }: SiftRsXformResolvePreaggArgs,
) -> Result<(), SiftError> {
    unsafe {
        if out_view.is_null() || ok_out.is_null() {
            return Err(invalid_err("null resolve_preagg arg"));
        }
        *ok_out = false;
        let mut host = PgResolveHost {
            rel: base_rel.cast(),
            part: part.cast(),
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
        let mut folded_gs = ptr::null_mut();
        if !res.initial_event.states.is_empty() && !res.initial_event.col_digests.is_empty() {
            let mut ev_c = CSiftTransformEventView::default();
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
            crate::f2::storage::compact::digest::sift_rs_xform_build_folded_gs(
                (&raw const ev_c).cast(),
                c_srcs.len() as u32,
                c_srcs.as_ptr().cast(),
                &mut folded_gs,
            )?;
        }
        let raw = pg_dup_slice(&res.backing)?;
        let (h, srcs_off) = (res.hdr, CLNG_HDR_BYTES);
        let grans_off = srcs_off + (h.nsources as usize) * CLNG_SRC_BYTES;
        let dicts_off = grans_off + (h.ngranules as usize) * CLNG_GRAN_BYTES;
        let codes_off = dicts_off + (h.ndicts as usize) * CLNG_DICT_BYTES;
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
        Ok(())
    }
}
pub unsafe fn sift_rs_xform_source_gens(
    base_rel: *mut c_void,
    part: *const sift_pg_col::host::types::CSiftPart,
    part_gen: u64,
    gens_set: *mut c_void,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if ok_out.is_null() {
            return Err(invalid_err("null source_gens ok_out"));
        }
        *ok_out = false;
        let mut host = PgResolveHost {
            rel: base_rel.cast(),
            part,
            prev: ptr::null(),
        };
        let Some(gens) = collect_source_gens_bfs(&mut host, part_gen)? else {
            return Ok(());
        };
        for g in gens {
            let mut eb = SiftErrBuf::default();
            let st = sift_f2_pg_u64set_add_try(gens_set, g, &mut eb);
            sift_pg_base::pg::error::check_status(st, &eb)?;
        }
        *ok_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_xform_to_scope_log(
    rel: *mut HostRel,
    log_out: *mut CSiftLineageLog,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (Some(lo), Some(ok)) = (log_out.as_mut(), ok_out.as_mut()) else {
            return Err(invalid_err("null to_scope_log arg"));
        };
        *lo = FromZeros::new_zeroed();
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
        let raw_ptr = pg_dup_slice(&built.raw)?;
        let evs_ptr = if ndir > 0 {
            let bytes = (ndir as usize) * core::mem::size_of::<CSiftLineageEvent>();
            let p = pg_alloc(ptr::null_mut(), bytes, false).cast::<CSiftLineageEvent>();
            if p.is_null() {
                return Err(oom_err());
            }
            for (i, m) in built.events.iter().enumerate() {
                let ev = CSiftLineageEvent {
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
                    old_parts: opt_off_ptr::<
                        crate::storage::compact::xform::draft::CSiftLineagePartRef,
                    >(raw_ptr, m.old_off, u32::from(m.nold))
                    .cast_mut(),
                    old_fold: opt_off_ptr::<u64>(raw_ptr, m.fold_off, u32::from(m.nold)).cast_mut(),
                    folded_att_bloom: m.folded_att_bloom,
                    has_folded_bloom: m.has_folded_bloom,
                    _pad: [0; 7],
                    new_parts: opt_off_ptr::<
                        crate::storage::compact::xform::draft::CSiftLineagePartRef,
                    >(raw_ptr, m.new_off, u32::from(m.nnew))
                    .cast_mut(),
                    gran_map: opt_off_ptr::<
                        crate::storage::compact::xform::draft::CSiftLineageGranMap,
                    >(raw_ptr, m.map_off, u32::from(m.nmap))
                    .cast_mut(),
                    folded: ptr::null_mut(),
                };
                *p.add(i) = ev;
            }
            p
        } else {
            ptr::null_mut()
        };
        *log_out = CSiftLineageLog {
            hdr: CSiftLineageLogHdr {
                magic: SIFT_LINEAGE_MAGIC,
                version: SIFT_LINEAGE_VERSION,
                nevents: ndir.min(u32::from(u16::MAX)) as u16,
                next_seq: built.next_seq,
            },
            nevents: ndir,
            pad: 0,
            events: evs_ptr,
            raw: raw_ptr,
        };
        *ok_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_xform_has_folded(
    rel: *mut HostRel,
    retired: &[u64],

    deltas_only: bool,
    rows_inout: *mut u64,
    folded_out: *mut bool,
) -> Result<(), SiftError> {
    if folded_out.is_null() {
        return Err(invalid_err("null folded_out"));
    }
    let ret_slice = retired;
    let mut host = PgResolveHost {
        rel,
        part: ptr::null(),
        prev: ptr::null(),
    };
    let (folded, add_rows) =
        check_has_folded_events(&mut host, ret_slice, deltas_only, !rows_inout.is_null())?;
    unsafe {
        *folded_out = folded;
        if !rows_inout.is_null() {
            *rows_inout = (*rows_inout).wrapping_add(add_rows);
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_xform_read_preagg_corrs(
    base_rel: *mut c_void,
    part_gen: u64,
    previous: *const c_void,
    out: *mut CSiftTransformPreaggCorrs,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if out.is_null() || ok_out.is_null() {
            return Err(invalid_err("null read_preagg_corrs arg"));
        }
        *out = FromZeros::new_zeroed();
        *ok_out = false;
        let mut host = PgResolveHost {
            rel: base_rel.cast(),
            part: ptr::null(),
            prev: previous,
        };
        let Some(res) = collect_preagg_corrs_bfs(&mut host, part_gen, !previous.is_null())? else {
            return Ok(());
        };
        let corrs_ptr = pg_dup_slice(&res.corrs)?;
        let pay_ptr = pg_dup_slice(&res.payload)?;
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
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_xform_max_seq_at_ver(
    dir: &[CSiftTransformDirEntry],

    max_manifest_version: u64,
    seq_out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if seq_out.is_null() {
            return Err(invalid_err("null seq_out"));
        }
        let entries: Vec<SiftTransformDirEntry> = (dir).iter().map(c_dir_to_rust).collect();
        *seq_out = max_seq_at_manifest_version(&entries, max_manifest_version);
        Ok(())
    }
}
