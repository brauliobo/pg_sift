//! The memory a parallel derived build shares between its leader and workers.
//!
//! The shared area holds the header and the packed lookup view. The part area holds the source parts, the
//! emitted records, then either the dirty ranges and their prior records or the staged ranges and their bytes.
use super::parallel::{BuildLeader, ParCommonHead};
use crate::preagg::derived::abi::{SiftConnStamp, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::preagg::lookup::rdep::{sift_derived_list_view_pack, sift_derived_list_view_unpack};
use crate::preagg::payload::section_flags;
use crate::preagg::pdl::*;
use crate::shared::LookupView;
use core::cell::UnsafeCell;
use core::mem::{offset_of, size_of};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_abi::handles::SiftParLeader;
use sift_f2_derived::parallel::{
    DIRTY_RANGE_BYTES, PREAGG_RANGE_BYTES, SOURCE_PART_BYTES, SiftDerivedDirtyLayout, dirty_layout, range_span,
};
use sift_f2_preagg::ops_abi_types::PreaggRange;
use sift_pg_base::guard::{opt_slice, write_slice};
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_storage::storage::derived::split::DirtyRange;

const _: () = assert!(size_of::<SiftDerivedSourcePart>() as u64 == SOURCE_PART_BYTES);
const _: () = assert!(size_of::<DirtyRange>() as u64 == DIRTY_RANGE_BYTES);
const _: () = assert!(size_of::<PreaggRange>() as u64 == PREAGG_RANGE_BYTES);
const COMMON_WORDS: usize = 11;
const FILE_SET_BYTES: usize = 52;
const SPILLED: u64 = u64::MAX;

/// What the leader decided before it started the workers.
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct BuildConfig {
    pub(super) base: u32,
    pub(super) refresh_heap: u32,
    pub(super) view_bytes: usize,
    pub(super) range_bytes: u64,
    pub(super) budget: u64,
    pub(super) nparts: u32,
    pub(super) nranges: u32,
    pub(super) ndirty: u32,
    pub(super) npriors: u32,
    pub(super) record_cap: u32,
    pub(super) link_mode: u8,
    pub(super) has_patched: bool,
    pub(super) creating: bool,
    pub(super) report_progress: bool,
    pub(super) lookup_certified: bool,
    pub(super) lookup_cert_full: bool,
    pub(super) certified_lookup: [SiftConnStamp; 2],
}

impl BuildConfig {
    const fn has_files(&self) -> bool {
        self.record_cap == 0
    }
}

/// Claims and totals the participants add to.
#[repr(C)]
#[derive(Default)]
pub(super) struct Progress {
    next: AtomicU32,
    nrecords: AtomicU32,
    range_used: AtomicU64,
    pub(super) rows_rescanned: AtomicU64,
    pub(super) rows_copied: AtomicU64,
    pub(super) rows_carried: AtomicU64,
    pub(super) granules_read: AtomicU64,
    pub(super) bytes_decoded: AtomicU64,
    #[cfg(feature = "testing")]
    pub(super) summary_reused: AtomicU64,
}

#[repr(C)]
struct Header {
    common: UnsafeCell<[u32; COMMON_WORDS]>,
    files: UnsafeCell<[u8; FILE_SET_BYTES]>,
    config: BuildConfig,
    progress: Progress,
}
const _: () = assert!(offset_of!(Header, files) == 44);

pub(super) const fn shared_bytes(view_bytes: usize) -> usize {
    size_of::<Header>() + view_bytes
}

/// One participant's mapping of a parallel build.
pub(super) struct SharedBuild {
    head: *const Header,
    area: *mut u8,
    at: SiftDerivedDirtyLayout,
}

impl SharedBuild {
    /// Fills the areas of `leader` for its workers.
    ///
    /// # Safety
    /// `leader` was set up with [`shared_bytes`] of the view and the part area `config` describes, its workers
    /// have not started, and `view` takes `config.view_bytes` when it is packed.
    pub(super) unsafe fn create(
        leader: &BuildLeader,
        common: ParCommonHead,
        config: BuildConfig,
        parts: &[SiftDerivedSourcePart],
        dirty: &[DirtyRange],
        priors: &[SiftDerivedRecord],
        view: Option<LookupView<'_>>,
    ) -> Result<Self, SiftError> {
        let head = leader.shared().cast::<Header>();
        // SAFETY: no worker runs yet, so the areas are exclusively ours; `attach` derives the offsets of
        // every array from the counts in `config`, the lengths of the slices copied here.
        unsafe {
            (&raw mut (*head).common).cast::<ParCommonHead>().write(common);
            (&raw mut (*head).config).write(config);
            (&raw mut (*head).progress).write(Progress::default());
            if let Some(view) = view.filter(|_| config.view_bytes > 0) {
                pg_try_call(|| sift_derived_list_view_pack(&*view.handle.as_ptr(), head.add(1).cast()))?;
            }
            let build = Self::attach(head.cast(), leader.area());
            build.area.cast::<SiftDerivedSourcePart>().copy_from_nonoverlapping(parts.as_ptr(), parts.len());
            build.at::<DirtyRange>(build.at.ranges_off).copy_from_nonoverlapping(dirty.as_ptr(), dirty.len());
            build.at::<SiftDerivedRecord>(build.at.priors_off).copy_from_nonoverlapping(priors.as_ptr(), priors.len());
            for slot in build.range_slots() {
                slot.get().write(PreaggRange::default());
            }
            if config.has_files() {
                sift_pdl_pg_shared_file_set_init(build.files().cast(), leader.segment())?;
            }
            Ok(build)
        }
    }

    /// # Safety
    /// `shared` and `area` map a build [`SharedBuild::create`] filled and stay mapped for the value's life.
    pub(super) unsafe fn attach(shared: *const u8, area: *mut u8) -> Self {
        let head = shared.cast::<Header>();
        let c = unsafe { &(*head).config };
        let at = dirty_layout(c.nparts, c.record_cap, c.ndirty, c.npriors);
        Self { head, area, at }
    }

    /// Opens the files the workers write to in the segment of this worker.
    pub(super) fn attach_files(&self, segment: *mut SiftParLeader) -> Result<(), SiftError> {
        if self.config().has_files() {
            sift_pdl_pg_shared_file_set_attach(self.files().cast(), segment.cast())?;
        }
        Ok(())
    }

    /// # Safety
    /// `snapshot` and `cx` are live for as long as the returned view.
    pub(super) unsafe fn open_view<'v>(
        &self,
        snapshot: &sift_abi::HostSnap,
        cx: &sift_abi::HostMemCtx,
    ) -> Result<LookupView<'v>, SiftError> {
        let bytes = self.config().view_bytes;
        // SAFETY: `create` packed the view right after the header, and nobody else has the copy.
        unsafe {
            let view = pg_try_call(|| {
                NonNull::new(sift_derived_list_view_unpack(
                    self.head.add(1).cast(),
                    bytes,
                    &*snapshot.as_ptr(),
                    sift_pg_base::pg::context(cx.as_ptr()),
                ))
            })?;
            Ok(LookupView::new(view.ok_or_else(|| SiftError::invariant("a packed lookup view cannot be read"))?))
        }
    }

    fn head(&self) -> &Header {
        // SAFETY: `attach` requires a mapped, initialized header; its plain fields never change afterwards.
        unsafe { &*self.head }
    }

    pub(super) fn config(&self) -> &BuildConfig {
        &self.head().config
    }

    pub(super) fn progress(&self) -> &Progress {
        &self.head().progress
    }

    fn files(&self) -> *mut u8 {
        self.head().files.get().cast()
    }

    fn at<T>(&self, offset: u64) -> *mut T {
        // SAFETY: every offset comes from the layout of the mapped area.
        unsafe { self.area.add(offset as usize).cast() }
    }

    /// # Safety
    /// `create` initialized `n` elements at `offset`, and nobody writes them while the slice is in use.
    unsafe fn array<T>(&self, offset: u64, n: u32) -> &[T] {
        unsafe { opt_slice(self.at(offset), n as usize) }
    }

    pub(super) fn parts(&self) -> &[SiftDerivedSourcePart] {
        // SAFETY: `create` filled the array and nobody writes it afterwards.
        unsafe { self.array(0, self.config().nparts) }
    }

    pub(super) fn dirty(&self) -> &[DirtyRange] {
        // SAFETY: as for `parts`.
        unsafe { self.array(self.at.ranges_off, self.config().ndirty) }
    }

    pub(super) fn priors(&self) -> &[SiftDerivedRecord] {
        // SAFETY: as for `parts`.
        unsafe { self.array(self.at.priors_off, self.config().npriors) }
    }

    fn range_slots(&self) -> &[UnsafeCell<PreaggRange>] {
        // SAFETY: the area holds this many plain headers, all zero until a participant stages one.
        unsafe { self.array(self.at.ranges_off, self.config().nranges) }
    }

    fn range_bytes(&self, offset: u64) -> *mut u8 {
        let headers = u64::from(self.config().nranges) * PREAGG_RANGE_BYTES;
        self.at(self.at.ranges_off + headers + offset)
    }

    /// The next unit below `limit`, or none once a session waits for the lock of this build.
    pub(super) fn claim(&self, limit: u32) -> Option<u32> {
        let next = &self.progress().next;
        if crate::host::sift_maint_step_lock_waiter() {
            next.store(limit, Ordering::SeqCst);
            return None;
        }
        Some(next.fetch_add(1, Ordering::SeqCst)).filter(|at| *at < limit)
    }

    /// The next range a worker builds; the last one is the leader's.
    pub(super) fn claim_range(&self) -> Option<u32> {
        let at = self.progress().next.fetch_add(1, Ordering::SeqCst);
        Some(at).filter(|at| at + 1 < self.config().nranges)
    }

    pub(super) fn shares_records(&self) -> bool {
        self.config().record_cap > 0
    }

    /// Hands the records of one unit to the leader.
    pub(super) fn share(&self, records: &[SiftDerivedRecord]) -> Result<(), SiftError> {
        let (n, cap) = (records.len() as u32, self.config().record_cap);
        let at = self.progress().nrecords.fetch_add(n, Ordering::SeqCst);
        if at > cap || n > cap - at {
            return Err(SiftError::invariant("a parallel build emitted more records than it reserved"));
        }
        // SAFETY: the addition reserved `at..at + n`, inside the array, for this call alone.
        unsafe {
            self.at::<SiftDerivedRecord>(self.at.records_off)
                .add(at as usize)
                .copy_from_nonoverlapping(records.as_ptr(), records.len());
        }
        Ok(())
    }

    /// The span of range `at` and the place its summary goes to.
    pub(super) fn stage(&self, at: u32) -> RangeStage<'_> {
        let (first, end) = range_span(self.parts()[0].part.ngranules, self.config().nranges, at);
        RangeStage { build: self, at, first, end }
    }

    fn reserve(&self, len: u64) -> Option<u64> {
        let (bytes, cap) = (len.next_multiple_of(8), self.config().range_bytes);
        let used = &self.progress().range_used;
        used.try_update(Ordering::SeqCst, Ordering::SeqCst, |off| (bytes <= cap - off).then(|| off + bytes)).ok()
    }

    /// Leaves the records of this worker in its own file, for a build that reserved no shared records.
    pub(super) fn write_links(&self, rows: u64, records: &[SiftDerivedRecord]) -> Result<(), SiftError> {
        let n = records.len() as c_int;
        sift_pdl_pg_buf_file_create_file_set(
            self.files().cast(),
            file_name("links", sift_pdl_worker_number())?.as_ptr(),
            (&raw const rows).cast(),
            (&raw const n).cast(),
            records.as_ptr().cast_mut().cast(),
            size_of::<u64>() as u64,
            size_of::<c_int>() as u64,
            size_of_val(records) as u64,
        )
    }

    /// Waits for the workers of `leader`; what they shared is readable from then on.
    pub(super) fn wait(&mut self, leader: &BuildLeader) -> Result<Finished<'_>, SiftError> {
        leader.wait()?;
        Ok(Finished(self))
    }
}

fn file_name(kind: &str, at: i32) -> Result<CString, SiftError> {
    CString::new(format!("{kind}-{at}")).map_err(|_| SiftError::invariant("invalid file name"))
}

/// Where a participant leaves the summary of one granule range.
pub(crate) struct RangeStage<'a> {
    build: &'a SharedBuild,
    at: u32,
    pub(crate) first: u32,
    pub(crate) end: u32,
}

impl RangeStage<'_> {
    /// Keeps `range` and its section for the leader. Returns `false` when the caller has to write it itself.
    pub(crate) fn stage(&self, section: &[u8], mut range: PreaggRange) -> Result<bool, SiftError> {
        range.len = section.len() as u64;
        let by_granule = self.build.shares_records();
        let whole = range.first == self.first && range.ngranules == self.end - self.first;
        if by_granule && (range.len == 0 || !whole) {
            return Ok(false);
        }
        if !section.is_empty() {
            range.format_flags = u32::from(section_flags(section));
            match self.build.reserve(range.len) {
                Some(offset) => {
                    range.buffer_offset = offset;
                    // SAFETY: `reserve` returned a free span of this length.
                    unsafe { write_slice(self.build.range_bytes(offset), section) };
                }
                None if by_granule => return Ok(false),
                None => {
                    range.buffer_offset = SPILLED;
                    self.spill(section)?;
                }
            }
        }
        // SAFETY: this participant claimed range `at`, so nobody else touches its slot before the leader waits.
        unsafe { self.build.range_slots()[self.at as usize].get().write(range) };
        Ok(true)
    }

    fn spill(&self, section: &[u8]) -> Result<(), SiftError> {
        sift_pdl_pg_buf_file_create_file_set(
            self.build.files().cast(),
            file_name("granules", self.at as i32)?.as_ptr(),
            section.as_ptr().cast(),
            ptr::null(),
            ptr::null_mut(),
            section.len() as u64,
            0,
            0,
        )
    }
}

/// A build whose workers are done.
pub(super) struct Finished<'a>(&'a SharedBuild);

impl Finished<'_> {
    pub(super) fn build(&self) -> &SharedBuild {
        self.0
    }

    pub(super) fn records(&self) -> &[SiftDerivedRecord] {
        let n = self.0.progress().nrecords.load(Ordering::SeqCst).min(self.0.config().record_cap);
        // SAFETY: `share` filled `0..n` and the workers are gone.
        unsafe { self.0.array(self.0.at.records_off, n) }
    }

    pub(super) fn ranges(&self) -> &[PreaggRange] {
        // SAFETY: `create` initialized every slot and the workers are gone.
        unsafe { self.0.array(self.0.at.ranges_off, self.0.config().nranges) }
    }

    #[cfg(feature = "testing")]
    pub(super) fn spilled_bytes(&self) -> impl Iterator<Item = u64> {
        let spilled = self.ranges().iter().filter(|r| r.buffer_offset == SPILLED);
        spilled.map(|r| r.len)
    }

    /// The bytes of range `at`, read back from its file when they did not fit the shared buffer.
    ///
    /// # Safety
    /// Nobody uses the bytes once the current context is gone.
    pub(super) unsafe fn range_data(&self, at: usize) -> Result<&[u8], SiftError> {
        let range = &self.ranges()[at];
        if range.buffer_offset != SPILLED {
            // SAFETY: `stage` put the range there, and nobody writes to it after `wait`.
            return Ok(unsafe { opt_slice(self.0.range_bytes(range.buffer_offset), range.len as usize) });
        }
        let name = file_name("granules", at as i32)?;
        let data = sift_pdl_pg_read_range(self.0.files().cast(), name.as_ptr(), range.len)?;
        // SAFETY: the file had this many bytes, and the caller keeps the context.
        Ok(unsafe { opt_slice(data.cast::<u8>(), range.len as usize) })
    }

    /// The rescanned rows and records worker `at` left in its file.
    pub(super) fn links(&self, at: c_int) -> Result<(u64, PgRecords), SiftError> {
        let name = file_name("links", at)?;
        let (n, records, rows) = sift_pdl_pg_read_links(self.0.files().cast(), name.as_ptr())?;
        Ok((rows, PgRecords(records.cast(), n as usize)))
    }
}

/// Records PostgreSQL allocated for us.
pub(super) struct PgRecords(*mut SiftDerivedRecord, usize);

impl PgRecords {
    pub(super) fn as_slice(&self) -> &[SiftDerivedRecord] {
        // SAFETY: `links` read this many records into the allocation.
        unsafe { opt_slice(self.0, self.1) }
    }

    pub(super) fn free(self) -> Result<(), SiftError> {
        pfree_pg(self.0.cast())
    }
}
