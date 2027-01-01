use crate::f2::storage::common::compact_visit;
use crate::storage::abi::PartViewRef;
use core::cell::RefCell;
use core::mem::{align_of, offset_of, size_of};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_compact::digest::{CompactLineageHdr, CompactLineageSrc};
use sift_f2_compact::visit::CompactVisit;
use sift_pg_base::pg::RelFields as _;
const CLNG_HDR_BYTES: usize = 56;
const CLNG_SRC_BYTES: usize = 40;
const CLNG_GRAN_BYTES: usize = 16;
const CLNG_DICT_BYTES: usize = 16;
use crate::f2::storage::abi::base::pg_alloc;
use crate::f2::storage::abi::structs::{CSiftCompactLineageSrc, CSiftTransformEventView};
use crate::f2::storage::common::oom_err;
/// C-ABI mirror of `SiftCompactLineageView` (120 bytes).
pub use crate::f2::storage::compact::lineage::CSiftCompactLineageView;
use crate::f2::storage::compact::xform::root_cache::{
    CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
use crate::guard::opt_slice;
/// C-ABI mirror of `SiftLineageLog` (40 bytes).
pub use crate::host::CSiftLineageLog;
use crate::host::SiftDerivedLedger;
pub use crate::host::{CSiftLineageEvent, LineageLists};
pub use sift_abi::ffi::CSiftCompactLineageHdr;
pub use sift_f2_compact::compact_xform_ops_wire_types::{CSiftLineageEventHdr, CSiftLineageLogHdr};
pub use sift_f2_compact::xform::PreaggCorrsOut;
use sift_f2_compact::xform::{
    CachedFoldedGs, CachedResolvedLineage, ResolveHost, ResolvedLineageCache, ResolvedLineageKey, RootDirData,
    RootDirSlices, SIFT_LINEAGE_MAGIC, SIFT_LINEAGE_VERSION, XformEventData, build_scope_log_wire,
    check_has_folded_events, collect_preagg_corrs_bfs, collect_source_gens_bfs, max_seq_at_manifest_version,
    resolve_preagg_chain,
};
use sift_f2_compact::xform_wire::OutIdxEntry;
use sift_f2_wire::transform_log::{
    SiftTransformColDigest, SiftTransformCorrection, SiftTransformDict, SiftTransformDirEntry, SiftTransformPart,
    SiftTransformRun, SiftTransformState,
};
use sift_host::SiftError;
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageHdr>() == 56);
const _: () = assert!(core::mem::size_of::<CSiftCompactLineageView>() == 120);
const _: () = assert!(core::mem::size_of::<CSiftLineageLog<'_>>() == 40);
const _: () = assert!(size_of::<CSiftTransformDirEntry>() == size_of::<SiftTransformDirEntry>());
const _: () = assert!(align_of::<CSiftTransformDirEntry>() == align_of::<SiftTransformDirEntry>());
const _: () = assert!(
    offset_of!(CSiftTransformDirEntry, seq) == offset_of!(SiftTransformDirEntry, seq)
        && offset_of!(CSiftTransformDirEntry, event_gen) == offset_of!(SiftTransformDirEntry, event_gen)
        && offset_of!(CSiftTransformDirEntry, header_blk) == offset_of!(SiftTransformDirEntry, header_blk)
        && offset_of!(CSiftTransformDirEntry, flags) == offset_of!(SiftTransformDirEntry, flags)
        && offset_of!(CSiftTransformDirEntry, manifest_after) == offset_of!(SiftTransformDirEntry, manifest_after)
);
const _: () = assert!(size_of::<CSiftTransformOutEntry>() == size_of::<OutIdxEntry>());
const _: () = assert!(align_of::<CSiftTransformOutEntry>() == align_of::<OutIdxEntry>());
const _: () = assert!(
    offset_of!(CSiftTransformOutEntry, out_gen) == offset_of!(OutIdxEntry, out_gen)
        && offset_of!(CSiftTransformOutEntry, dir_idx) == offset_of!(OutIdxEntry, dir_idx)
        && offset_of!(CSiftTransformOutEntry, dst_idx) == offset_of!(OutIdxEntry, dst_idx)
);
sift_pg_base::pg_backend_local! {
    static RESOLVED_LINEAGE_CACHE: RefCell<ResolvedLineageCache> =
        RefCell::new(ResolvedLineageCache::new());
}
unsafe extern "C" {
    pub(crate) fn sift_f2_pg_xform_root_free(rv: *mut CSiftTransformRootView);
    pub(crate) fn sift_f2_pg_xform_visit(tag: core::ffi::c_int);
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_f2_pg_xform_read_root_try(rel: *mut HostRel, rv_out: *mut CSiftTransformRootView, ok_out: &mut bool);
}
pub(crate) fn pg_dup_slice<'a, T: Copy>(src: &[T]) -> Result<Option<sift_pg_base::pg::PgSlice<'a, T>>, SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    if src.is_empty() {
        return Ok(None);
    }
    let cx = unsafe { McxtRef::from_raw(crate::storage::abi::base::sift_f2d_current_mcxt()) };
    cx.copy_slice(src).map(Some)
}
pub(crate) fn section_start(bytes: &[u8], offset: usize, count: u32) -> Option<&u8> {
    (count != 0).then(|| &bytes[offset])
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
    OutIdxEntry { out_gen: o.out_gen, dir_idx: o.dir_idx, dst_idx: o.dst_idx }
}
#[inline]
pub(crate) fn rust_out_to_c(o: &OutIdxEntry) -> CSiftTransformOutEntry {
    CSiftTransformOutEntry { out_gen: o.out_gen, dir_idx: o.dir_idx, dst_idx: o.dst_idx }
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
    rel: &HostRel,
    entry: &SiftTransformDirEntry,
    load_corrs: bool,
) -> Result<Option<XformEventData>, SiftError> {
    let ce = rust_dir_to_c(entry);
    let view = crate::f2::storage::compact::xform::batch::sift_rs_xform_read_event_full(rel, &ce, load_corrs)?;
    PgResolveHost::take_event(view)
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
struct RootViewGuard(CSiftTransformRootView);
impl Drop for RootViewGuard {
    fn drop(&mut self) {
        unsafe { sift_f2_pg_xform_root_free(&mut self.0) };
    }
}
#[inline]
fn root_view_slices(rv: &CSiftTransformRootView) -> RootDirSlices<'_> {
    let (dir, out_idx) = unsafe {
        (
            {
                let ptr: *const SiftTransformDirEntry = rv.dir.cast();
                opt_slice(ptr, rv.dir_hdr.ndir as usize)
            },
            {
                let ptr: *const OutIdxEntry = rv.out_idx.cast();
                opt_slice(ptr, rv.dir_hdr.nout_idx as usize)
            },
        )
    };
    RootDirSlices { next_seq: rv.root.next_seq, retired_seq: rv.dir_hdr.retired_seq, dir, out_idx }
}
fn resolved_lineage_key(
    base_rel: &HostRel,
    part_gen: u64,
    header_blk: u32,
    ngranules: u32,
    nrows: u64,
    previous: Option<&SiftDerivedLedger>,
) -> ResolvedLineageKey {
    let loc = base_rel.locator();
    let (
        prev_ptr,
        prev_root_blk,
        prev_n,
        prev_gens,
        prev_spec_hash,
        prev_manifest_ver,
        prev_linked_rows,
        prev_epoch_digest,
    ) = if let Some(p) = previous {
        (
            ptr::from_ref(p).addr(),
            p.root_blk,
            p.n,
            p.gens.get(),
            p.header.spec_hash,
            p.header.synced_base_manifest_version,
            p.header.total_linked_rows,
            p.epoch_digest,
        )
    } else {
        (0, 0, 0, 0, 0, 0, 0, 0)
    };
    ResolvedLineageKey {
        locator: [loc.spc_oid, loc.db_oid, loc.rel_number],
        part_gen,
        header_blk,
        ngranules,
        nrows,
        prev_ptr,
        prev_root_blk,
        prev_n,
        prev_gens,
        prev_spec_hash,
        prev_manifest_ver,
        prev_linked_rows,
        prev_epoch_digest,
    }
}
unsafe fn materialize_lineage_view(
    cached: &CachedResolvedLineage,
    out_view: &mut CSiftCompactLineageView,
) -> Result<(), SiftError> {
    unsafe {
        let raw = sift_pg_base::pg::mem::alloc_slice_current(&cached.backing)?;
        let backing = opt_slice(raw, cached.backing.len());
        let (h, srcs_off) = (cached.hdr, CLNG_HDR_BYTES);
        let grans_off = srcs_off + (h.nsources as usize) * CLNG_SRC_BYTES;
        let dicts_off = grans_off + (h.ngranules as usize) * CLNG_GRAN_BYTES;
        let codes_off = dicts_off + (h.ndicts as usize) * CLNG_DICT_BYTES;
        *out_view = CSiftCompactLineageView {
            hdr: to_c_clng_hdr(h),
            sources: section_start(backing, srcs_off, h.nsources).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
            grans: section_start(backing, grans_off, h.ngranules).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
            dicts: section_start(backing, dicts_off, h.ndicts).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
            codes: section_start(backing, codes_off, h.ncodes).map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
            gran_att_bloom: section_start(backing, cached.bloom_off, u32::from(cached.bloom_off > 0))
                .map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
            event_folded_gs: ptr::null_mut(),
            backing: raw.cast(),
            legacy_join: false,
            _pad: [0; 7],
        };
        if let Some(folded) = &cached.folded_gs {
            crate::storage::compact::digest::build_folded_states(folded, out_view)?;
        }
        Ok(())
    }
}
fn event_view_to_owned(ev: &CSiftTransformEventView) -> Result<XformEventData, SiftError> {
    unsafe {
        let (srcs, outs) = (
            {
                let ptr: *const SiftTransformPart = ev.srcs.cast();
                opt_slice(ptr, ev.hdr.nsrc as usize)
            },
            {
                let ptr: *const SiftTransformPart = ev.outs.cast();
                opt_slice(ptr, ev.hdr.nout as usize)
            },
        );
        let runs = {
            let ptr: *const SiftTransformRun = ev.runs.cast();
            opt_slice(ptr, ev.hdr.nruns as usize)
        };
        let states = {
            let ptr: *const SiftTransformState = ev.states.cast();
            opt_slice(ptr, ev.hdr.nstates as usize)
        };
        let (dicts, codes) = (
            {
                let ptr: *const SiftTransformDict = ev.dicts.cast();
                opt_slice(ptr, ev.hdr.ndicts as usize)
            },
            opt_slice(ev.codes, ev.hdr.ncodes as usize),
        );
        let col_digests = {
            let ptr: *const SiftTransformColDigest = ev.col_digests.cast();
            opt_slice(ptr, ev.ncol_digests as usize)
        };
        let (corrs, corr_payload) = if !ev.corrs.is_null() {
            let cs = {
                let ptr: *const SiftTransformCorrection = ev.corrs.cast();
                opt_slice(ptr, ev.hdr.ncorrections as usize)
            };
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
struct PgResolveHost<'a> {
    rel: &'a HostRel,
    part: Option<PartViewRef<'a>>,
    prev: Option<&'a SiftDerivedLedger>,
}
impl PgResolveHost<'_> {
    fn take_event(view: Option<CSiftTransformEventView>) -> Result<Option<XformEventData>, SiftError> {
        let Some(mut ev) = view else {
            return Ok(None);
        };
        let res = event_view_to_owned(&ev);
        unsafe { crate::f2::storage::compact::xform::batch::sift_transform_event_free(&mut ev) };
        res.map(Some)
    }
}
impl ResolveHost for PgResolveHost<'_> {
    fn visit(&mut self, visit: CompactVisit) {
        compact_visit(visit);
    }
    fn read_cached_part_event(&mut self, part_gen: u64, header_blk: u32) -> Result<Option<XformEventData>, SiftError> {
        Self::take_event(crate::storage::compact::xform::batch::sift_rs_xform_read_cached_part_ev(
            self.rel, part_gen, header_blk,
        )?)
    }
    fn read_root(&mut self) -> Result<Option<RootDirData>, SiftError> {
        self.with_root(|_, rv_opt| {
            Ok(rv_opt.map(|r| RootDirData {
                next_seq: r.next_seq,
                retired_seq: r.retired_seq,
                dir: r.dir.to_vec(),
                out_idx: r.out_idx.to_vec(),
            }))
        })
    }
    fn with_root<R, F>(&mut self, f: F) -> Result<R, SiftError>
    where
        F: FnOnce(&mut Self, Option<RootDirSlices<'_>>) -> Result<R, SiftError>,
    {
        let mut rv = CSiftTransformRootView::default();
        let mut ok = false;
        unsafe {
            sift_pg_base::host_result!(sift_f2_pg_xform_read_root_try(self.rel.as_ptr(), &mut rv, &mut ok))?;
        }
        if !ok {
            return f(self, None);
        }
        let guard = RootViewGuard(rv);
        let slices = root_view_slices(&guard.0);
        f(self, Some(slices))
    }
    fn read_event(
        &mut self,
        entry: &SiftTransformDirEntry,
        load_corrs: bool,
    ) -> Result<Option<XformEventData>, SiftError> {
        read_xform_event_via_c(self.rel, entry, load_corrs)
    }
    fn read_part_event(&mut self) -> Result<Option<XformEventData>, SiftError> {
        let Some(part) = self.part else { return Ok(None) };
        Self::take_event(crate::storage::compact::xform::batch::sift_rs_xform_read_part_ev(self.rel, part)?)
    }
    fn ledger_has_src(&mut self, src_gen: u64) -> Result<bool, SiftError> {
        self.prev.map_or(Ok(true), |ledger| Ok(ledger.find(src_gen)?.is_some()))
    }
}

pub unsafe fn sift_rs_xform_resolve_preagg(
    base_rel: &sift_abi::HostRel,
    part_gen: u64,
    header_blk: u32,
    ngranules: u32,
    nrows: u64,
    part: Option<PartViewRef<'_>>,
    previous: Option<&SiftDerivedLedger>,
    out_view: &mut CSiftCompactLineageView,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *ok_out = false;
        let cache_key = resolved_lineage_key(base_rel, part_gen, header_blk, ngranules, nrows, previous);
        let hit = RESOLVED_LINEAGE_CACHE.with(|c| {
            let cache = c.borrow();
            if let Some(entry) = cache.get(&cache_key) {
                materialize_lineage_view(entry, out_view)?;
                Ok::<bool, SiftError>(true)
            } else {
                Ok(false)
            }
        })?;
        if hit {
            *ok_out = true;
            return Ok(());
        }
        let mut host = PgResolveHost { rel: base_rel, part, prev: previous };
        let Some(res) = resolve_preagg_chain(
            &mut host,
            part_gen,
            header_blk,
            ngranules,
            nrows,
            part.is_some(),
            previous.is_some(),
        )?
        else {
            return Ok(());
        };
        let folded_gs = if !res.initial_event.states.is_empty() && !res.initial_event.col_digests.is_empty() {
            Some(CachedFoldedGs {
                version: res.initial_event.version,
                flags: res.initial_event.flags,
                nsrc: res.initial_event.srcs.len() as u32,
                states: res.initial_event.states,
                col_digests: res.initial_event.col_digests,
                initial_srcs: res.initial_srcs,
            })
        } else {
            None
        };
        let cached = CachedResolvedLineage { hdr: res.hdr, backing: res.backing, bloom_off: res.bloom_off, folded_gs };
        materialize_lineage_view(&cached, out_view)?;
        RESOLVED_LINEAGE_CACHE.with(|c| c.borrow_mut().put(cache_key, cached));
        *ok_out = true;
        Ok(())
    }
}
/// The generations that the events of the log say `part` was made from, or `None` when the log does not know it.
///
/// # Safety
/// `rel` is open, and `part` is an open part of it.
pub(crate) unsafe fn sift_rs_xform_source_gens(
    rel: &HostRel,
    part: PartViewRef<'_>,
) -> Result<Option<Vec<u64>>, SiftError> {
    unsafe { sift_f2_pg_xform_visit(2) };
    collect_source_gens_bfs(&mut PgResolveHost { rel, part: Some(part), prev: None }, part.part_gen())
}
pub unsafe fn sift_rs_xform_to_scope_log(
    rel: &HostRel,
    log_out: &mut CSiftLineageLog<'_>,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *log_out = sift_pg_base::zero::FromZeros::new_zeroed();
        *ok_out = false;
        let mut host = PgResolveHost { rel, part: None, prev: None };
        let Some(built) = build_scope_log_wire(&mut host)? else {
            return Ok(());
        };
        let ndir = built.events.len() as u32;
        use crate::storage::abi::plain::records;
        use sift_f2_compact::compact_xform_draft_abi_types::CSiftLineageGranMap;
        let raw_ptr = pg_dup_slice(&built.raw)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
        let raw = opt_slice(raw_ptr, built.raw.len());
        let evs_ptr = if ndir > 0 {
            let bytes = (ndir as usize) * core::mem::size_of::<CSiftLineageEvent<'_>>();
            let p = pg_alloc(None, bytes, false).cast::<CSiftLineageEvent<'_>>();
            if p.is_null() {
                return Err(oom_err());
            }
            for (i, m) in built.events.iter().enumerate() {
                let hdr = CSiftLineageEventHdr {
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
                };
                let lists = LineageLists {
                    old_parts: records(&raw[m.old_off..m.fold_off])?,
                    old_fold: records(&raw[m.fold_off..m.new_off])?,
                    new_parts: records(&raw[m.new_off..m.map_off])?,
                    gran_map: records(
                        &raw[m.map_off..m.map_off + usize::from(m.nmap) * size_of::<CSiftLineageGranMap>()],
                    )?,
                    folded: &[],
                };
                p.add(i).write(CSiftLineageEvent::new(hdr, lists, m.has_folded_bloom.then_some(m.folded_att_bloom)));
            }
            p
        } else {
            ptr::null_mut()
        };
        let hdr = CSiftLineageLogHdr {
            magic: SIFT_LINEAGE_MAGIC,
            version: SIFT_LINEAGE_VERSION,
            nevents: ndir.min(u32::from(u16::MAX)) as u16,
            next_seq: built.next_seq,
        };
        *log_out = CSiftLineageLog::new(hdr, ndir, evs_ptr, raw_ptr);
        *ok_out = true;
        Ok(())
    }
}
pub fn sift_rs_xform_has_folded(
    rel: &HostRel,
    retired: &[u64],
    deltas_only: bool,
    rows: Option<&mut u64>,
    folded_out: &mut bool,
) -> Result<(), SiftError> {
    let mut host = PgResolveHost { rel, part: None, prev: None };
    let (folded, add_rows) = check_has_folded_events(&mut host, retired, deltas_only, rows.is_some())?;
    *folded_out = folded;
    if let Some(rows) = rows {
        *rows = rows.wrapping_add(add_rows);
    }
    Ok(())
}
pub fn sift_transform_read_preagg_corrs(
    base_rel: &HostRel,
    part_gen: u64,
    previous: &SiftDerivedLedger,
) -> Result<Option<PreaggCorrsOut>, SiftError> {
    let mut host = PgResolveHost { rel: base_rel, part: None, prev: Some(previous) };
    collect_preagg_corrs_bfs(&mut host, part_gen, true)
}
pub(crate) fn sift_rs_xform_max_seq_at_ver(dir: &[CSiftTransformDirEntry], max_manifest_version: u64) -> u64 {
    let entries: Vec<_> = dir.iter().map(c_dir_to_rust).collect();
    max_seq_at_manifest_version(&entries, max_manifest_version)
}
