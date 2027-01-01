//! A search that several processes or threads run together: its shared memory and what one participant does there.

mod area;
mod wakeup;

use crate::eval_abi::CSiftFilter;
use crate::host::unwrap_or_raise;
use crate::rank_abi::{CSiftParHit, CUnit};
use crate::views::FilterView;
use area::Area;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ops::Range;
use core::ptr;
use sift_abi::PgDsaArea;
use sift_abi::handles::SiftParShared;
use sift_abi::heap::{heapify, sift_down};
use sift_bm25::parallel::{Published, Slot, Stored};
type Board = sift_bm25::parallel::Board<crate::eval_abi::CSiftFilterSB>;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use wakeup::Wakeup;

const STREAM_CHUNK: usize = 512;

/// The shared memory of a search; one `Slot` for each planned participant follows.
#[repr(C)]
#[derive(Debug)]
struct SearchShare {
    board: Board,
    changed: Wakeup,
}

/// C-ABI mirror of `SiftPar` in `include/bm25/segment/segment.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftPar {
    pub sh: *mut SiftParShared,
    pub area: *mut PgDsaArea,
}

/// One process or thread of a parallel search.
#[derive(Clone, Copy, Debug)]
pub struct Searcher<'a> {
    share: &'a SearchShare,
    slots: &'a [Slot],
    area: Area<'a>,
    /// None before `attach`, and for a participant that came after the result was taken.
    slot: Option<usize>,
}

impl CSiftPar {
    /// The search this names, none for a serial one.
    ///
    /// # Safety
    /// `sift_par_init` prepared `sh`, which stays mapped with its area for `'a`.
    pub unsafe fn participant<'a>(&self) -> Option<Searcher<'a>> {
        // SAFETY: the caller vouches for the memory, and participants change it through atomics only.
        let share = unsafe { self.sh.cast::<SearchShare>().as_ref() }?;
        let (behind, planned) = (self.sh.cast::<SearchShare>().wrapping_add(1).cast::<Slot>(), share.board.planned());
        // SAFETY: `sift_par_init` wrote a slot for each planned participant behind the share, and the caller vouches for the area.
        let (slots, area) = unsafe { (opt_slice(behind, planned as usize), Area(self.area.as_ref())) };
        Some(Searcher { share, slots, area, slot: None })
    }
}

impl<'a> Searcher<'a> {
    pub fn attach(&mut self) -> Result<(), SiftError> {
        self.slot = self.share.board.attach();
        if self.slot.is_some_and(|slot| slot >= self.slots.len()) {
            return Err(SiftError::invariant("sift: more parallel participants than planned"));
        }
        Ok(())
    }

    pub fn board(&self) -> &'a Board {
        &self.share.board
    }

    fn publish<T: Copy>(&self, to: &Published<T>, values: &[T]) -> Result<(), SiftError> {
        to.publish(self.area.store(values)?);
        self.share.changed.notify();
        Ok(())
    }

    /// Waits for values that another participant makes.
    fn shared<T: Copy>(&self, values: &'a Published<T>) -> Result<&'a [T], SiftError> {
        let at = self.share.changed.wait_for(|| values.get())?;
        // SAFETY: published values were stored in the area of this search and are never written again.
        unsafe { self.area.read(at) }
    }

    /// The statistics and the directory the leader exported.
    pub fn bind(&self) -> Result<&'a [u8], SiftError> {
        self.shared(&self.board().bind)
    }

    pub fn set_bind(&self, bind: &[u8]) -> Result<(), SiftError> {
        self.publish(&self.board().bind, bind)
    }

    /// Units that no other participant scores.
    pub fn next_units(&self, units: usize) -> Option<Range<usize>> {
        self.slot.and_then(|_| self.board().next_units(units))
    }

    pub fn next_task(&self, tasks: u64) -> Option<u64> {
        self.slot.and_then(|_| self.board().next_task(tasks))
    }

    /// The units of the search. One participant makes them.
    pub fn units(&self, make: impl FnOnce() -> Result<Vec<CUnit>, SiftError>) -> Result<&'a [CUnit], SiftError> {
        let units = &self.board().units;
        if units.claim() {
            self.publish(units, &make()?)?;
        }
        self.shared(units)
    }

    pub fn publish_filter(&self, filter: &CSiftFilter, view: &FilterView<'_>) -> Result<(), SiftError> {
        let board = self.board();
        board.set_filter_counts([filter.exact_pages, filter.lossy_pages, filter.tuples]);
        self.publish(&board.filter_rows, view.rows)?;
        self.publish(&board.filter, view.sbs)
    }

    /// The filter another participant built. It lies in the shared memory.
    pub fn filter(&self) -> Result<CSiftFilter, SiftError> {
        let board = self.board();
        let (sbs, rows) = (self.shared(&board.filter)?, self.shared(&board.filter_rows)?);
        let [exact_pages, lossy_pages, tuples] = board.filter_counts();
        let (nsb, nrow) = (sbs.len() as i64, rows.len() as i64);
        Ok(CSiftFilter {
            sb: sbs.as_ptr().cast_mut(),
            nsb,
            row: rows.as_ptr().cast_mut(),
            nrow,
            exact_pages,
            lossy_pages,
            tuples,
            mcxt: ptr::null_mut(),
            capsb: nsb,
            caprow: nrow,
        })
    }

    /// Leaves with these hits. True for the participant that emits the result.
    pub fn finish(&self, hits: &[CSiftParHit]) -> Result<bool, SiftError> {
        let Some(slot) = self.slot else { return Ok(false) };
        self.slots[slot].put(self.area.store(hits)?);
        Ok(self.board().finish())
    }

    /// The hits of a participant that left them all at once.
    fn hits(&self, slot: &'a Slot) -> Result<&'a [CSiftParHit], SiftError> {
        if slot.streams() {
            return Ok(&[]);
        }
        // SAFETY: a participant that does not stream stores its hits once, before it finishes.
        unsafe { self.area.read(slot.hits()) }
    }

    fn attached(&self) -> &'a [Slot] {
        &self.slots[..self.board().attached()]
    }

    /// The hits of all participants.
    pub fn collect(&self) -> Result<Vec<CSiftParHit>, SiftError> {
        let hits = self.attached().iter().map(|slot| self.hits(slot)).collect::<Result<Vec<_>, _>>()?;
        Ok(hits.concat())
    }

    /// True when a participant streams or the hits of all are more than `most`.
    pub fn needs_stream(&self, most: usize) -> bool {
        let slots = self.attached();
        slots.iter().any(Slot::streams) || slots.iter().map(|slot| slot.hits().len).sum::<usize>() > most
    }

    /// Leaves with the hits `next` appends, chunk by chunk. True for the participant that emits the result, which keeps its hits.
    pub fn finish_streaming(
        &self,
        next: impl FnMut(&mut Vec<CSiftParHit>, usize) -> Result<(), SiftError>,
    ) -> Result<bool, SiftError> {
        let Some(slot) = self.slot.map(|slot| &self.slots[slot]) else { return Ok(false) };
        slot.set_streams(true);
        if self.board().finish() {
            slot.set_streams(false);
            return Ok(true);
        }
        let streamed = self.stream(slot, next);
        slot.end();
        self.share.changed.notify();
        streamed.map(|()| false)
    }

    fn stream(
        &self,
        slot: &Slot,
        mut next: impl FnMut(&mut Vec<CSiftParHit>, usize) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let room = self.area.store(&[CSiftParHit::default(); STREAM_CHUNK])?;
        slot.put(Stored::new(room.at, 0));
        let mut chunk = Vec::with_capacity(STREAM_CHUNK);
        while !self.board().drained() {
            chunk.clear();
            next(&mut chunk, STREAM_CHUNK)?;
            if chunk.is_empty() {
                break;
            }
            // SAFETY: the emitter reads the room only between `offer` and `take`.
            slot.offer(unsafe { self.area.overwrite(room, &chunk) }?);
            self.share.changed.notify();
            self.share.changed.wait_for(|| (!slot.waits_for_emitter() || self.board().drained()).then_some(()))?;
        }
        Ok(())
    }

    /// Copies the next chunk of a stream, nothing once it is over.
    fn next_chunk(&self, slot: &Slot, chunk: &mut Vec<CSiftParHit>) -> Result<(), SiftError> {
        if let Some(at) = self.share.changed.wait_for(|| slot.offered())? {
            // SAFETY: the participant leaves an offered chunk alone until `take`.
            chunk.extend_from_slice(unsafe { self.area.read(at) }?);
            slot.take();
            self.share.changed.notify();
        }
        Ok(())
    }

    /// Hands the hits of all participants to `emit`, the best first, until it returns false. `own` appends the hits this one kept.
    pub fn merge(
        &self,
        own: Option<impl FnMut(&mut Vec<CSiftParHit>, usize) -> Result<(), SiftError>>,
        emit: impl FnMut(&CSiftParHit) -> Result<bool, SiftError>,
    ) -> Result<(), SiftError> {
        let merged = self.merge_inputs(own, emit);
        self.board().drain();
        self.share.changed.notify();
        merged
    }

    fn merge_inputs(
        &self,
        mut own: Option<impl FnMut(&mut Vec<CSiftParHit>, usize) -> Result<(), SiftError>>,
        mut emit: impl FnMut(&CSiftParHit) -> Result<bool, SiftError>,
    ) -> Result<(), SiftError> {
        let kept = own.as_ref().and(self.slot);
        let mut refill = |input: &mut Input<'a>| -> Result<bool, SiftError> {
            if input.at < input.hits().len() {
                return Ok(true);
            }
            input.at = 0;
            match &mut input.source {
                Source::Stored(hits) => *hits = &[],
                Source::Stream(slot, chunk) => {
                    chunk.clear();
                    self.next_chunk(slot, chunk)?;
                }
                Source::Own(chunk) => {
                    chunk.clear();
                    own.as_mut().map_or(Ok(()), |own| own(chunk, STREAM_CHUNK))?;
                }
            }
            Ok(!input.hits().is_empty())
        };
        let mut inputs = Vec::with_capacity(self.attached().len());
        for (i, slot) in self.attached().iter().enumerate() {
            let source = if kept == Some(i) {
                Source::Own(Vec::new())
            } else if slot.streams() {
                Source::Stream(slot, Vec::new())
            } else {
                Source::Stored(self.hits(slot)?)
            };
            let mut input = Input { source, at: 0 };
            if refill(&mut input)? {
                inputs.push(input);
            }
        }
        heapify(&mut inputs, Input::before);
        while let Some(top) = inputs.first_mut() {
            let hit = top.hits()[top.at];
            top.at += 1;
            if !emit(&hit)? {
                break;
            }
            if !refill(top)? {
                inputs.swap_remove(0);
            }
            sift_down(&mut inputs, 0, Input::before);
        }
        Ok(())
    }

    /// Gives the shared values back to the area.
    ///
    /// # Safety
    /// Nobody uses this search any more.
    unsafe fn free(&self) -> Result<(), SiftError> {
        let board = self.board();
        // SAFETY: the caller's; each value has room of its own.
        unsafe {
            self.slots.iter().try_for_each(|slot| self.area.free(slot.hits()))?;
            self.area.free(board.bind.get().unwrap_or_default())?;
            self.area.free(board.filter.get().unwrap_or_default())?;
            self.area.free(board.filter_rows.get().unwrap_or_default())?;
            self.area.free(board.units.get().unwrap_or_default())
        }
    }
}

enum Source<'a> {
    Own(Vec<CSiftParHit>),
    Stream(&'a Slot, Vec<CSiftParHit>),
    Stored(&'a [CSiftParHit]),
}

/// The hits of one participant in the merge.
struct Input<'a> {
    source: Source<'a>,
    at: usize,
}

impl Input<'_> {
    fn hits(&self) -> &[CSiftParHit] {
        match &self.source {
            Source::Own(hits) | Source::Stream(_, hits) => hits,
            Source::Stored(hits) => hits,
        }
    }

    fn before(&self, other: &Self) -> bool {
        self.hits()[self.at].rank_cmp(&other.hits()[other.at]).is_lt()
    }
}

pub extern "C" fn sift_par_estimate(nworkers: c_int) -> usize {
    size_of::<SearchShare>() + planned(nworkers) as usize * size_of::<Slot>()
}

fn planned(nworkers: c_int) -> u32 {
    nworkers.max(0) as u32 + 1
}

/// # Safety
/// `sh` has `sift_par_estimate(nworkers)` bytes for this call alone.
pub unsafe extern "C" fn sift_par_init(sh: *mut SiftParShared, nworkers: c_int, nsb: u32) {
    let (share, planned) = (sh.cast::<SearchShare>(), planned(nworkers));
    // SAFETY: the caller lends the memory of the share and its slots.
    unsafe {
        share.write(SearchShare { board: Board::new(planned, nsb), changed: Wakeup::new() });
        (0..planned as usize).for_each(|i| share.add(1).cast::<Slot>().add(i).write(Slot::default()));
    }
}

/// # Safety
/// `sift_par_init` prepared `sh`, `area` is its area, and nobody uses the search any more.
pub unsafe extern "C" fn sift_par_free(sh: *mut SiftParShared, area: *mut PgDsaArea) {
    // SAFETY: the caller's.
    let freed = unsafe { CSiftPar { sh, area }.participant().map_or(Ok(()), |search| search.free()) };
    unwrap_or_raise(freed);
}

/// # Safety
/// As for `sift_par_free`, and `sh` has room for `nworkers`.
pub unsafe extern "C" fn sift_par_reinit(sh: *mut SiftParShared, area: *mut PgDsaArea, nworkers: c_int, nsb: u32) {
    // SAFETY: the caller's.
    unsafe {
        sift_par_free(sh, area);
        sift_par_init(sh, nworkers, nsb);
    }
}

/// # Safety
/// `sift_par_init` prepared `sh`, `area` is its area, and `data` has `len` readable bytes.
pub unsafe extern "C" fn sift_par_set_bind(sh: *mut SiftParShared, area: *mut PgDsaArea, data: *const u8, len: usize) {
    // SAFETY: the caller's.
    let (search, data) = unsafe { (CSiftPar { sh, area }.participant(), opt_slice(data, len)) };
    unwrap_or_raise(search.map_or(Ok(()), |search| search.set_bind(data)));
}

/// # Safety
/// As for `CSiftPar::participant`; `len` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_get_bind(par: *const CSiftPar, len: *mut usize) -> *const c_void {
    // SAFETY: the caller's.
    let bind = unwrap_or_raise(unsafe { (*par).participant() }.map_or(Ok(&[][..]), |search| search.bind()));
    // SAFETY: the caller's.
    unsafe { *len = bind.len() };
    bind.as_ptr().cast()
}

/// # Safety
/// `par` is a `CSiftPar` as for `CSiftPar::participant`; `lo` and `hi` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_next_range(par: *mut c_void, lo: *mut u32, hi: *mut u32) -> bool {
    // SAFETY: the caller's.
    let range = unsafe { (*par.cast::<CSiftPar>()).participant() }.and_then(|search| search.board().next_range());
    // SAFETY: the caller's.
    range.is_some_and(|range| unsafe {
        *lo = range.start;
        *hi = range.end;
        true
    })
}
