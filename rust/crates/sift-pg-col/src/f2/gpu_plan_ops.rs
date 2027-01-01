use crate::f2::gpu_chunk::{StoredChunk, read_chunk};
pub use crate::f2::gpu_plan::GpuPlan;
use crate::f2::gpu_plan::{GpuColumns, pg_hash_combine64, plan_granules, sift_r3_gpu_load_granule_view};
use crate::host::types::CGranuleView;
use core::ffi::{c_int, c_void};
use core::ops::{Deref, DerefMut, Range};
use core::ptr::{self, NonNull};
use sift_abi::{HostMemCtx, HostRel};
use sift_gpu::job::{Chunk, Granule, NO_CHUNK};
use sift_gpu::scan_exec::GpuPlanView;
use sift_gpu::{SIFT_VK_MAXCOLS, SiftVkKey, SiftVkTabKey, wire_gran_meta};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard};
use sift_pg_base::zero::FromZeros;
/// A [`GpuPlan`] in a memory context of its own, which drops it also after an error.
#[derive(Debug)]
pub struct GpuPlanBox {
    cx: *mut HostMemCtx,
    plan: NonNull<GpuPlan>,
}
impl GpuPlanBox {
    /// # Safety
    /// The box is not used after `mcxt` is reset, and the relation stays open until then.
    pub unsafe fn open(q: &GpuColumns<'_>, mcxt: *mut HostMemCtx) -> Result<(Self, GpuPlanView), SiftError> {
        // SAFETY: the caller keeps the parent alive; both contexts belong to this plan.
        unsafe {
            let cx = McxtRef::from_raw(mcxt).child(c"sift gpu plan")?;
            let load_cx = cx.child(c"sift gpu chunks")?.as_ptr();
            let plan = GpuPlan {
                rel: ptr::null_mut(),
                ncols: 0,
                kinds: Vec::new(),
                parts: Vec::new(),
                part_of: Vec::new(),
                local: Vec::new(),
                gran: Vec::new(),
                keys: Vec::new(),
                view: ptr::null(),
                key: SiftVkTabKey::default(),
                load_cx,
            };
            let (plan, _) = pg_own_box(cx.as_ptr(), plan)?;
            let mut plan = Self { cx: cx.as_ptr(), plan: NonNull::new_unchecked(plan) };
            match plan_granules(&mut plan, q, mcxt, cx.as_ptr()) {
                Ok(view) => Ok((plan, view)),
                Err(error) => {
                    plan.close();
                    Err(error)
                }
            }
        }
    }
    pub fn close(self) {
        // SAFETY: the context is this plan's own, and the plan is not used after this.
        unsafe { crate::host::f2_store::pg_mcxt_delete(self.cx) };
    }
}
impl Deref for GpuPlanBox {
    type Target = GpuPlan;
    fn deref(&self) -> &GpuPlan {
        // SAFETY: the context keeps the plan until `close`.
        unsafe { self.plan.as_ref() }
    }
}
impl DerefMut for GpuPlanBox {
    fn deref_mut(&mut self) -> &mut GpuPlan {
        // SAFETY: as in `deref`, and this is the only way to the plan.
        unsafe { self.plan.as_mut() }
    }
}
/// The strings of a text column in one part, sorted. A chunk of the column holds their positions.
#[derive(Clone, Copy, Debug)]
pub struct Dictionary<'a> {
    ends: &'a [u32],
    bytes: &'a [u8],
}
impl<'a> Dictionary<'a> {
    /// `ends` is where each string starts and the last one ends.
    pub fn new(ends: &'a [u32], bytes: &'a [u8]) -> Self {
        Self { ends, bytes }
    }
    pub fn string(self, code: usize) -> Option<&'a [u8]> {
        let ends = self.ends.get(code..code + 2)?;
        self.bytes.get(ends[0] as usize..ends[1] as usize)
    }
    /// The position of `text`, or -1.
    pub fn code(self, text: &[u8]) -> i64 {
        let count = self.ends.len().saturating_sub(1);
        sift_host::sort::binary_search_usize(0, count, |at| self.string(at).unwrap_or_default().cmp(text))
            .map_or(-1, |at| at as i64)
    }
}
/// The chunks of some granules in memory, which it frees when it is dropped.
#[derive(Debug)]
pub struct Loaded<'p> {
    plan: &'p GpuPlan,
    granules: Range<u32>,
    chunks: Vec<StoredChunk<'p>>,
}
impl Loaded<'_> {
    /// The granule after the last one.
    pub fn end(&self) -> u32 {
        self.granules.end
    }
    pub fn table_key(&self) -> SiftVkTabKey {
        let bounds = [u64::from(self.granules.start), u64::from(self.granules.end)];
        let key = self.plan.key;
        SiftVkTabKey { granules: bounds.into_iter().fold(key.granules, pg_hash_combine64), ..key }
    }
    pub fn chunks(&self) -> Vec<Chunk<'_>> {
        self.chunks.iter().map(StoredChunk::chunk).collect()
    }
    pub fn granules(&self) -> Vec<Granule<'_>> {
        let ncols = self.plan.ncols;
        let granule = |(at, id): (usize, u32)| {
            let mut cols = [NO_CHUNK; SIFT_VK_MAXCOLS];
            cols.iter_mut().take(ncols).zip(at * ncols..).for_each(|(col, chunk)| *col = chunk as u32);
            let granule = &self.plan.gran[id as usize];
            Granule { id, nrows: granule.nrows, dead: granule.dead.as_deref(), cols }
        };
        self.granules.clone().enumerate().map(granule).collect()
    }
}
impl Drop for Loaded<'_> {
    fn drop(&mut self) {
        // SAFETY: only this value points into the context, and it gives the chunks out for less than its own life.
        unsafe { crate::host::f2_store::pg_mcxt_reset(self.plan.load_cx) };
    }
}
/// The chunks of a granule and what they take on the way to the device, `None` when that is too much, or why the device
/// does not take one of them.
type ReadGranule<'p> = Result<Option<(Vec<StoredChunk<'p>>, u64)>, &'static str>;
impl GpuPlan {
    /// The part list that the plan was made from.
    pub fn part_list(&self) -> *const sift_abi::handles::SiftPlanSnapshot {
        self.view
    }
    pub fn ngran(&self) -> u32 {
        self.gran.len() as u32
    }
    pub fn nparts(&self) -> u32 {
        self.parts.len() as u32
    }
    pub fn chunk_keys(&self) -> Vec<SiftVkKey> {
        self.keys.clone()
    }
    /// The id and the generation of the part of a granule, and its number in the part.
    pub fn locate(&self, granule: u32) -> (u32, u64, u32) {
        let part = &self.parts[self.part_of[granule as usize] as usize];
        (part.part_id, part.part_gen, self.local[granule as usize])
    }
    pub fn part_granules(&self, part: u32) -> Range<u32> {
        let part = &self.parts[part as usize];
        part.g0..part.g0 + part.nsel
    }
    pub fn dictionary(&self, part: u32, slot: usize) -> Dictionary<'_> {
        let view = &self.parts[part as usize].dict[slot];
        // SAFETY: the plan holds the pin of the part, whose dictionary has one end more than strings.
        unsafe {
            let ends = opt_slice(view.off, view.n as usize + 1);
            Dictionary { ends, bytes: opt_slice(view.bytes.cast(), ends.last().map_or(0, |&end| end as usize)) }
        }
    }
    /// Reads the chunks of the granules from the first on that fit in `max_bytes`, without those marked in `resident`, or
    /// says why the device does not take one of them.
    pub fn load(
        &mut self,
        granules: Range<u32>,
        max_bytes: u64,
        resident: Option<&[u8]>,
    ) -> Result<Result<Loaded<'_>, &'static str>, SiftError> {
        let plan = &*self;
        // SAFETY: the context is this plan's own and outlives the guard.
        let _cx = unsafe { PgMcxtGuard::switch(plan.load_cx) };
        let mut loaded = Loaded { plan, granules: granules.start..granules.start, chunks: Vec::new() };
        let mut bytes = 0;
        for g in granules.clone() {
            let room = if g == granules.start { u64::MAX } else { max_bytes.saturating_sub(bytes) };
            match plan.read_granule(g as usize, room, resident)? {
                Err(why) => return Ok(Err(why)),
                Ok(None) => break,
                Ok(Some((chunks, taken))) => {
                    loaded.chunks.extend(chunks);
                    loaded.granules.end = g + 1;
                    bytes += taken;
                }
            }
        }
        Ok(Ok(loaded))
    }
    /// Reads into the current memory context.
    fn read_granule(&self, g: usize, room: u64, resident: Option<&[u8]>) -> Result<ReadGranule<'_>, SiftError> {
        let mut total = wire_gran_meta(self.ncols, self.gran[g].dead.is_some());
        if total > room {
            return Ok(Ok(None));
        }
        let (part, granule, at) = (&self.parts[self.part_of[g] as usize], self.local[g], g * self.ncols);
        let keys = &self.keys[at..at + self.ncols];
        let mut chunks: Vec<_> = keys.iter().map(|&key| StoredChunk::named(key)).collect();
        let is_wanted = |c: &usize| resident.is_none_or(|resident| resident[at + c] == 0);
        let wanted: Vec<usize> = (0..self.ncols).filter(is_wanted).collect();
        if wanted.is_empty() {
            return Ok(Ok(Some((chunks, total))));
        }
        let numbers: Vec<c_int> = wanted.iter().map(|&c| part.phys[c] as c_int + 1).collect();
        let mut view: CGranuleView = FromZeros::new_zeroed();
        let mut planned = false;
        // SAFETY: the plan holds the relation and the pin of the part, and the slices give the lengths.
        unsafe {
            sift_r3_gpu_load_granule_view(
                self.rel,
                part.part.cast(),
                granule,
                self.gran[g].nrows,
                numbers.as_ptr(),
                numbers.len() as c_int,
                self.load_cx,
                &mut view,
                &mut planned,
            )
        }?;
        if !planned {
            return Ok(Err("a granule of the part is not the one planned"));
        }
        for c in wanted {
            // SAFETY: the view is loaded with the column into the context, which is reset only when the chunks are gone. The part
            // has one zone of each column for each of its granules.
            let read = unsafe {
                let zone = &*part.zone[c].add(granule as usize);
                read_chunk(&view, keys[c], part.phys[c], self.kinds[c], zone)
            };
            match read {
                Err(why) => return Ok(Err(why)),
                Ok(chunk) => chunks[c] = chunk,
            }
            total += chunks[c].len().next_multiple_of(8) as u64;
        }
        Ok(Ok((total <= room).then_some((chunks, total))))
    }
}
pub unsafe fn sift_r3_gpu_stage_has_pending(rel: &HostRel, out: &mut bool) {
    unsafe { *out = crate::host::f2_store::sift_stage_has_pending(rel.as_ptr()) };
}
pub unsafe fn sift_r3_gpu_dv_mask(
    rel: &HostRel,
    pin: *mut c_void,
    gl: u32,
    snap: Option<&sift_abi::HostSnap>,
    mask_out: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut dg = ptr::null();
        crate::host::f2_part::sift_r3_pin_dv_granule(rel.as_ptr(), pin, gl, &mut dg)?;
        if dg.is_null() {
            return Ok(false);
        }
        let mut n = 0u16;
        sift_pg_base::host_result!(crate::host::f2_store::sift_r3_dv_mask64(
            dg,
            snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr),
            mask_out,
            &mut n
        ))?;
        Ok(true)
    }
}
