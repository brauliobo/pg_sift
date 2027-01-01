use crate::abi::bm::{SIFT_COL_CUT_MAX, SiftColFillC, SiftColSBRefC, SiftMemTrackerC, VersUnitC};
use crate::core::SiftCZoneC;
use crate::core::batch_dead::FoundColumns;
use crate::core::order_bound::SiftBoundC;
use crate::core::spool::EntrySet;
use crate::pagg::types::{SiftCLeafAggC, SiftCPaggSpecC};
use crate::seg_write::groups::KeyGroups;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftCDictC;
use crate::table::col::dict_ser::SiftCcPolicyC;
use crate::table::col::gorder::{SiftBlobC, StringInfoDataC};
use crate::table::col::ktab::SiftCKtab;
use crate::table::col::point::SiftCPackParC;
use core::ffi::c_int;
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum MirrorPrio {
    Order = 1,
    Points = 2,
    Zones = 3,
    Pagg = 4,
    Sets = 5,
    Head = 6,
    ZoneArr = 7,
}
#[derive(Copy, Clone, Debug)]
pub(crate) struct MirrorPiece {
    pub off: u64,
    pub len: u32,
    pub at: u32,
    pub prio: MirrorPrio,
}
#[derive(Debug)]
pub(crate) struct OrdBlock {
    pub nch: u32,
    pub nent: u32,
    pub nvals: u32,
    pub tab: SiftBlobC,
}

#[derive(Debug)]
pub(crate) struct WriterArray<T>(Option<NonNull<[T]>>);
impl<T> Default for WriterArray<T> {
    fn default() -> Self {
        Self(None)
    }
}
impl<T> core::ops::Deref for WriterArray<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: the writer context owns the initialized chunk until writer teardown.
        self.0.map_or(&[], |p| unsafe { p.as_ref() })
    }
}
impl<T> core::ops::DerefMut for WriterArray<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: the writer has exclusive access to its arrays.
        self.0.map_or(&mut [], |mut p| unsafe { p.as_mut() })
    }
}
impl<T: Copy + Default> WriterArray<T> {
    pub(super) unsafe fn grow(&mut self, cx: &HostMemCtx, len: usize) -> Result<(), SiftError> {
        let old = self.len();
        if len <= old {
            return Ok(());
        }
        let layout =
            core::alloc::Layout::array::<T>(len).map_err(|_| crate::common::corrupt_err("writer array too large"))?;
        // SAFETY: cx lives until writer teardown and the previous chunk belongs to this array.
        unsafe {
            let chunk = self
                .0
                .and_then(|p| sift_pg_base::pg::PgSlice::from_raw(p.as_ptr() as *mut [core::mem::MaybeUninit<T>]));
            let raw = match chunk {
                Some(chunk) => crate::common::pg_realloc(chunk, layout.size())?.into_raw().cast::<u8>(),
                None => {
                    crate::common::pg_alloc_aligned(Some(cx), layout.size(), layout.align(), false)?.as_mut_ptr().cast()
                }
            };
            let ptr = NonNull::new_unchecked(raw.cast::<T>());
            let mut tail = NonNull::slice_from_raw_parts(ptr.add(old).cast::<core::mem::MaybeUninit<T>>(), len - old);
            tail.as_mut().fill(core::mem::MaybeUninit::new(T::default()));
            self.0 = Some(NonNull::slice_from_raw_parts(ptr, len));
        }
        Ok(())
    }
    pub(super) fn data(&self) -> Option<&[T]> {
        self.0.map(|p| unsafe { p.as_ref() })
    }
    pub(super) fn release(&mut self) {
        if let Some(p) = self.0.take() {
            unsafe { crate::table::host_helpers::host_free(p.cast::<T>().as_ptr()) };
        }
    }
}
#[derive(Debug)]
pub(crate) struct PointAcc {
    pub key: WriterArray<i64>,
    pub row: WriterArray<u32>,
    pub tid: WriterArray<u64>,
    pub n: u32,
    pub cap: u32,
    pub bad: bool,
    pub want: bool,
    pub tids: bool,
    pub ends: bool,
    pub tperm: bool,
    pub spool: bool,
    pub unordered: bool,
    pub last_key: i64,
    pub last_tid: u64,
    pub vals: EntrySet,
    pub nulls: EntrySet,
    pub ord: bool,
    pub gk: WriterArray<i64>,
    pub gok: WriterArray<u8>,
    pub ngk: WriterArray<i64>,
    pub ngok: WriterArray<u8>,
    pub ntid: WriterArray<u64>,
    pub nn: u32,
    pub ncap: u32,
    pub gcap: u32,
    pub ob: [OrdBlock; 2],
    pub nslots: u32,
    pub exact: bool,
    pub par: SiftCPackParC,
    pub nkeys: u32,
    pub words: u32,
    pub tab: StringInfoDataC,
}
impl Default for PointAcc {
    fn default() -> Self {
        use sift_pg_base::zero::FromZeros;
        Self {
            key: Default::default(),
            row: Default::default(),
            tid: Default::default(),
            n: Default::default(),
            cap: Default::default(),
            bad: Default::default(),
            want: Default::default(),
            tids: Default::default(),
            ends: Default::default(),
            tperm: Default::default(),
            spool: Default::default(),
            unordered: Default::default(),
            last_key: Default::default(),
            last_tid: Default::default(),
            vals: EntrySet::default(),
            nulls: EntrySet::default(),
            ord: Default::default(),
            gk: Default::default(),
            gok: Default::default(),
            ngk: Default::default(),
            ngok: Default::default(),
            ntid: Default::default(),
            nn: Default::default(),
            ncap: Default::default(),
            gcap: Default::default(),
            ob: core::array::from_fn(|_| OrdBlock { nch: 0, nent: 0, nvals: 0, tab: FromZeros::new_zeroed() }),
            nslots: Default::default(),
            exact: Default::default(),
            par: FromZeros::new_zeroed(),
            nkeys: Default::default(),
            words: Default::default(),
            tab: FromZeros::new_zeroed(),
        }
    }
}
#[derive(Debug, Default)]
pub(crate) struct CountAcc {
    pub rows: WriterArray<u32>,
    pub bad: bool,
}
#[derive(Debug)]
pub(crate) struct SetAcc {
    pub blobs: StringInfoDataC,
    pub off: WriterArray<u64>,
    pub any: bool,
    pub kinds: u32,
}
#[derive(Debug)]
pub struct ColSegWriter {
    pub tracker: SiftMemTrackerC,
    pub(crate) kg: Option<Box<KeyGroups>>,
    pub(crate) kg_known: bool,
    pub(crate) wt: Option<NonNull<sift_abi::HostWriteTarget>>,
    pub(crate) fill: Option<NonNull<SiftColFillC>>,
    pub(crate) found: Option<FoundColumns>,
    pub(crate) index_rows: u64,
    pub(crate) seg_gen: u64,
    pub(crate) schema: SiftColSchema,
    pub(crate) pol: Option<NonNull<[SiftCcPolicyC]>>,
    pub(crate) mcxt: NonNull<HostMemCtx>,
    pub(crate) scxt: NonNull<HostMemCtx>,
    pub(crate) dcxt: NonNull<HostMemCtx>,
    pub(crate) pcxt: NonNull<HostMemCtx>,
    pub(crate) sw: NonNull<CStreamWriter>,
    pub(crate) dict: Vec<Option<NonNull<SiftCDictC>>>,
    pub(crate) dictmap: Vec<WriterArray<u32>>,
    pub(crate) inl: Vec<bool>,
    pub(crate) zones: WriterArray<SiftCZoneC>,
    pub(crate) mirror: Vec<MirrorPiece>,
    pub(crate) mirror_bytes: Vec<u8>,
    pub(crate) lst: WriterArray<u64>,
    pub(crate) pagg: SiftCPaggSpecC,
    pub(crate) lagg: WriterArray<SiftCLeafAggC>,
    pub(crate) cubeoff: WriterArray<u64>,
    pub(crate) cube: StringInfoDataC,
    pub(crate) ecubeoff: WriterArray<u64>,
    pub(crate) ecube: StringInfoDataC,
    pub(crate) xcubeoff: WriterArray<u64>,
    pub(crate) xcube: StringInfoDataC,
    pub(crate) xecubeoff: WriterArray<u64>,
    pub(crate) xecube: StringInfoDataC,
    pub(crate) excepts: bool,
    pub(crate) anyexc: bool,
    pub(crate) anymeaslen: bool,
    pub(crate) pmask: WriterArray<u64>,
    pub(crate) sbdir: WriterArray<SiftColSBRefC>,
    pub(crate) nsb: u32,
    pub(crate) rows: u64,
    pub(crate) sb_lo: u32,
    pub(crate) sb_hi: u32,
    pub(crate) keycol: c_int,
    pub(crate) arrival: bool,
    pub(crate) ncut: usize,
    pub(crate) cut: [c_int; SIFT_COL_CUT_MAX],
    pub(crate) aim_rows: u32,
    pub(crate) keyed: bool,
    /// The bound of the first unit of a keyed segment.
    pub(crate) first_lo: Option<SiftBoundC>,
    pub(crate) format: u8,
    pub(crate) setting: u8,
    pub(crate) set: Vec<SetAcc>,
    pub(crate) anysets: bool,
    pub(crate) anypres: bool,
    pub(crate) anyrunl: bool,
    pub(crate) run: Vec<SetAcc>,
    pub(crate) anyruns: bool,
    pub(crate) anyheads: bool,
    pub(crate) hll: Vec<SetAcc>,
    pub(crate) anyhll: bool,
    pub(crate) kt: Option<NonNull<SiftCKtab>>,
    pub(crate) ktab: StringInfoDataC,
    pub(crate) cnt: Vec<CountAcc>,
    pub(crate) pt: Vec<PointAcc>,
    pub(crate) anypoints: bool,
    pub(crate) anyord: bool,
    pub(crate) anydual: bool,
    pub(crate) anydense: bool,
    pub(crate) anytextord: bool,
    pub(crate) anytextperm: bool,
    pub(crate) wantord: bool,
    pub(crate) wantends: bool,
    pub(crate) anyends: bool,
    pub(crate) anycompact: bool,
    pub(crate) anyseek: bool,
    pub(crate) anypacked: bool,
    pub(crate) anytids: bool,
    pub(crate) inexact: bool,
    pub(crate) dform: Vec<u8>,
    pub(crate) buf: StringInfoDataC,
    pub(crate) vunit: WriterArray<VersUnitC>,
    pub(crate) vblob: StringInfoDataC,
    pub(crate) anyver: bool,
    pub(crate) vmin: u32,
    pub(crate) vmax: u32,
}
impl ColSegWriter {
    pub(super) fn policy(&self, c: usize) -> Option<&SiftCcPolicyC> {
        self.pol.map(|p| unsafe { &p.as_ref()[c] })
    }
    pub(super) fn dictionary(&self, c: usize) -> Option<&SiftCDictC> {
        self.dict[c].map(|p| unsafe { p.as_ref() })
    }
}
pub fn sift_colw_rows(w: &ColSegWriter) -> u64 {
    w.rows
}
pub fn sift_colw_set_index_rows(w: &mut ColSegWriter, rows: u64) {
    w.index_rows = rows;
}
/// The bytes that the writer has written to its stream.
pub fn sift_colw_bytes(w: &ColSegWriter) -> u64 {
    // SAFETY: a writer holds its stream writer until it ends.
    unsafe { w.sw.as_ref().pos }
}
pub unsafe fn sift_colw_held(w: &mut ColSegWriter) -> usize {
    unsafe { crate::host::sift_mem_used(&mut w.tracker) }
}
pub fn sift_colw_full(w: &mut ColSegWriter) -> bool {
    unsafe {
        let pressure = crate::abi::bm::sift_r3_mem_pressure(&mut w.tracker, true);
        pressure >= crate::abi::bm::SOFT_MEMORY_PRESSURE || w.rows >= crate::abi::bm::SIFT_CPOINT_BUILD_ROWS
    }
}
pub fn sift_colw_entry_leaves(spec: &SiftCPaggSpecC, ncols: c_int, ords: &mut c_int) -> c_int {
    let (mut leaves, mut nords) = (0i32, 0i32);
    for c in 0..(ncols.max(0) as usize) {
        if spec.point_tid[c] || spec.gorder[c] {
            leaves += 1;
        }
        if spec.gorder[c] {
            nords += 1;
        }
    }
    *ords = nords;
    leaves
}
