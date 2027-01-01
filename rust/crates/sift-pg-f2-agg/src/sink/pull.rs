use crate::common::{call_eb, err_status, finish_out, result_to_status};
use crate::consts::SIFT_PF_WINDOW_GRANULES;
use crate::leaf::pg::{
    CF2Batch, CSiftLazyGranule, CSiftTidIndexEntry, RELKIND_INDEX, sift_f2agg_mcxt_create, sift_f2as_pg_err_raise,
    sift_f2as_pg_pin_unhold, sift_f2as_pg_rel_kind, sift_f2as_pg_vec_cursor_close, sift_f2as_pg_xid_cache_init,
    sift_r3_pg_cache_delete_context,
};
use crate::scan::fill::array::ScanArray;
use crate::sink::cells::vec_cell_size;
use crate::source::small::{CSiftF2ExtBatch, CSiftVexprMaskIn};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, align_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{HostMemCtx, HostPendingIndex, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_part::part_pull_prune_wire_types::CSiftF2PullStats;
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::SIFT_CELL_INT;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec, CSiftVecParts, SVEC_STRVIEW, sift_host_alloc_huge};
use sift_pg_base::c::sift_host_alloc;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::error::err_from_buf;
use sift_pg_base::pg::mcxt::{McxtRef, PgMcxtGuard, host_mcxt_reset};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{CGranVecCursor, CGranuleView};
use sift_pg_f2_storage::consts::SIFT_F2_PULL_MAX_CHILD;
use sift_pg_f2_storage::host::{CSiftF2ElemStream, CSiftF2PullCol, CSiftF2PullGroup, CSiftF2PullMask};
use sift_pg_f2_storage::manifest::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap};
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry, CSiftRowBuf,
};
use sift_pg_f2_storage::storage::part::pull_prune::abi::{CSiftF2PullPrune, CSiftF2PullSpec};
use sift_pg_table::types::{CSiftPlanSnapshot, CXidCache};
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};

static LAST_GCX_GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Copy, Clone, Debug)]
pub(crate) struct Arena(*mut HostMemCtx);

impl Arena {
    pub(crate) unsafe fn create(parent: *mut HostMemCtx, name: &'static CStr) -> Result<Self, SiftError> {
        // SAFETY: `parent` is either null or a live context; `name` is static.
        let cx = unsafe { call_eb(|eb| sift_f2agg_mcxt_create(parent, name.as_ptr(), eb)) }?;
        if cx.is_null() {
            return Err(SiftError::oom("failed to allocate pull memory context", ""));
        }
        Ok(Self(cx))
    }

    #[inline]
    pub(crate) const fn raw(&self) -> *mut HostMemCtx {
        self.0
    }

    #[inline]
    pub(crate) fn mcxt(&self) -> McxtRef<'_> {
        // SAFETY: `Arena` only holds a live memory context.
        unsafe { McxtRef::from_raw(self.0) }
    }

    /// # Safety
    /// Nothing previously allocated from this arena may be read after reset.
    #[inline]
    pub(crate) unsafe fn reset(&mut self) -> Result<(), SiftError> {
        // SAFETY: caller guarantees no allocation in `self` is still read.
        unsafe { host_mcxt_reset(self.0) }
    }

    #[inline]
    pub(crate) unsafe fn switch(&self) -> PgMcxtGuard {
        // SAFETY: `self.0` is a live context.
        unsafe { PgMcxtGuard::switch(self.0) }
    }

    pub(crate) fn alloc_aligned(&self, bytes: usize, align: usize, zero: bool) -> Result<*mut u8, SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.0` is a live context; `sift_host_alloc` returns aligned memory or null with `eb`.
        let p = unsafe { sift_host_alloc(self.0, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) };
        if p.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        Ok(p)
    }

    pub(crate) fn alloc_huge(&self, bytes: usize, align: usize, zero: bool) -> Result<*mut u8, SiftError> {
        let mut eb = SiftErrBuf::default();
        // SAFETY: `self.0` is a live context; `sift_host_alloc_huge` returns memory or null with `eb`.
        let p = unsafe { sift_host_alloc_huge(self.0, bytes.max(1), align, zero, &mut eb) };
        if p.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        Ok(p)
    }

    pub(crate) fn alloc_zeroed<T: FromZeros>(&self, n: usize) -> Result<*mut T, SiftError> {
        let bytes = n.checked_mul(size_of::<T>()).ok_or_else(|| SiftError::oom("pull allocation size overflow", ""))?;
        Ok(self.alloc_aligned(bytes, align_of::<T>(), true)?.cast::<T>())
    }

    pub(crate) fn alloc_uninit<T>(&self, n: usize) -> Result<*mut MaybeUninit<T>, SiftError> {
        let bytes = n.checked_mul(size_of::<T>()).ok_or_else(|| SiftError::oom("pull allocation size overflow", ""))?;
        Ok(self.alloc_aligned(bytes, align_of::<T>(), false)?.cast::<MaybeUninit<T>>())
    }

    pub(crate) fn alloc_val<T>(&self, val: T) -> Result<*mut T, SiftError> {
        let p = self.alloc_uninit::<T>(1)?;
        // SAFETY: `p` is freshly allocated and aligned for `T`.
        unsafe { Ok((*p).write(val)) }
    }

    pub(crate) unsafe fn dup_slice<T: Copy>(&self, src: *const T, count: c_int) -> Result<*mut T, SiftError> {
        if count <= 0 || src.is_null() {
            return Ok(ptr::null_mut());
        }
        let n = count as usize;
        let dst = self.alloc_uninit::<T>(n)?.cast::<T>();
        // SAFETY: `src` has `n` valid items and `dst` has room for `n` items.
        unsafe { copy_opt(src, dst, n) };
        Ok(dst)
    }
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct SinkCells {
    data: *mut u8,
    bytes: usize,
}

impl SinkCells {
    pub(crate) fn alloc(arena: &Arena, n: usize, elem_size: usize, zero: bool) -> Result<Self, SiftError> {
        let bytes = n
            .checked_mul(elem_size)
            .and_then(|b| b.checked_add(VEC_PAD))
            .ok_or_else(|| SiftError::oom("cell buffer overflow", ""))?;
        let data = arena.alloc_aligned(bytes, VEC_ALIGN, zero)?;
        Ok(Self { data, bytes })
    }

    pub(crate) fn alloc_huge(arena: &Arena, n: usize, elem_size: usize, zero: bool) -> Result<Self, SiftError> {
        let bytes = n
            .checked_mul(elem_size)
            .map(|b| b.max(1))
            .and_then(|b| b.checked_add(VEC_PAD))
            .ok_or_else(|| SiftError::oom("huge cell buffer overflow", ""))?;
        let data = arena.alloc_huge(bytes, VEC_ALIGN, zero)?;
        Ok(Self { data, bytes })
    }

    #[inline]
    pub(crate) const fn as_ptr(&self) -> *mut u8 {
        self.data
    }

    #[inline]
    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: `self.data` points to `self.bytes` writable bytes.
        unsafe { opt_slice_mut(self.data, self.bytes) }
    }
}

#[derive(Debug)]
pub(crate) struct PullColumn {
    pub(crate) spec: CSiftF2PullCol,
    pub(crate) cursor: CGranVecCursor,
    pub(crate) cursor_open: bool,
    pub(crate) valid: *mut u64,
    pub(crate) nan: *mut u64,
    pub(crate) bools: *mut i64,
    pub(crate) xtag: *mut u8,
}
sift_pg_base::from_zeros!(PullColumn);

#[derive(Debug)]
pub(crate) struct Mask {
    pub(crate) spec: CSiftF2PullMask,
    pub(crate) cursor: CGranVecCursor,
    pub(crate) cursor_open: bool,
    pub(crate) bits: *mut u64,
}
sift_pg_base::from_zeros!(Mask);

#[derive(Debug)]
pub(crate) struct PullGroup {
    pub(crate) spec: CSiftF2PullGroup,
    pub(crate) has_layout: bool,
    pub(crate) lay: CSiftArrayLayout,
    pub(crate) doc_valid: *mut u64,
    pub(crate) child_data: [*mut c_void; SIFT_F2_PULL_MAX_CHILD],
    pub(crate) child_valid: [*mut u64; SIFT_F2_PULL_MAX_CHILD],
    pub(crate) child_type: [u32; SIFT_F2_PULL_MAX_CHILD],
    pub(crate) child_dict: [*mut CSiftGranuleDict; SIFT_F2_PULL_MAX_CHILD],
    pub(crate) n_elems: u32,
    pub(crate) runs: *mut [u32; 2],
    pub(crate) nruns: usize,
    pub(crate) every_elem: bool,
}
sift_pg_base::from_zeros!(PullGroup);

impl PullGroup {
    pub(crate) fn reset_granule(&mut self) {
        self.has_layout = false;
        self.lay = CSiftArrayLayout {
            n_parents: 0,
            n_elems: 0,
            block_elem_off: ptr::null(),
            lengths: ptr::null(),
            offsets: ptr::null(),
        };
        self.doc_valid = ptr::null_mut();
        self.child_data = [ptr::null_mut(); SIFT_F2_PULL_MAX_CHILD];
        self.child_valid = [ptr::null_mut(); SIFT_F2_PULL_MAX_CHILD];
        self.child_type = [0; SIFT_F2_PULL_MAX_CHILD];
        self.child_dict = [ptr::null_mut(); SIFT_F2_PULL_MAX_CHILD];
        self.n_elems = 0;
        self.runs = ptr::null_mut();
        self.nruns = 0;
        self.every_elem = false;
    }
}

#[derive(Debug)]
pub(crate) struct EntryState {
    pub(crate) head: CSiftPartitionEntry,
    pub(crate) tail: CSiftPartTailView,
    pub(crate) manifest_version: u64,
    pub(crate) parts: *const CSiftPartDesc,
    pub(crate) nparts: usize,
    pub(crate) next_part: usize,
    pub(crate) px: *const HostPendingIndex,
}
sift_pg_base::from_zeros!(EntryState);

#[derive(Debug)]
pub(crate) struct PullPlace {
    pub(crate) staged_px: *const HostPendingIndex,
    pub(crate) plan: *const CSiftPlanSnapshot,
    pub(crate) next_entry: c_int,
    pub(crate) has_entry: bool,
    pub(crate) entry: EntryState,
    pub(crate) slab_pending: bool,
    pub(crate) pin: *mut CSiftF2PartPin,
    pub(crate) part: *mut CSiftPart,
    pub(crate) reading: bool,
    pub(crate) pd: *const CSiftPartDesc,
    pub(crate) dir: *const CGranuleDesc,
    pub(crate) dv: *const u8,
    pub(crate) tix: *const CSiftTidIndexEntry,
    pub(crate) cd: *mut CSiftColDeltaPartMap,
    pub(crate) unit_open: bool,
    pub(crate) unit_desc: *mut CSiftPartDesc,
    pub(crate) ahead: [u32; SIFT_PF_WINDOW_GRANULES],
    pub(crate) ahead_n: usize,
    pub(crate) ahead_at: usize,
}
sift_pg_base::from_zeros!(PullPlace);

impl PullPlace {
    #[inline]
    pub(crate) fn reset_ahead(&mut self) {
        self.ahead_n = 0;
        self.ahead_at = 0;
    }
}

#[derive(Debug)]
pub(crate) struct Granule {
    pub(crate) n: u32,
    pub(crate) next: u32,
    pub(crate) slice_off: u16,
    pub(crate) g: u32,
    pub(crate) gcx_gen: u64,
    pub(crate) rb: *mut CSiftRowBuf,
    pub(crate) slab_visible: bool,
    pub(crate) view: CGranuleView,
    pub(crate) lazy: CSiftLazyGranule,
    pub(crate) changes: *const CSiftColDeltaGranMap,
    pub(crate) tids: *const u64,
    pub(crate) live: *mut u64,
    pub(crate) poison: *mut u64,
}
sift_pg_base::from_zeros!(Granule);

impl Granule {
    #[inline]
    pub(crate) fn is_slab(&self) -> bool {
        !self.rb.is_null()
    }
}

#[derive(Debug)]
pub(crate) struct TableScan {
    pub(crate) scan: *mut c_void,
    pub(crate) run: *mut sift_abi::PgList,
    pub(crate) at: c_int,
    pub(crate) part: *mut c_void,
    pub(crate) batch: CF2Batch,
}

#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct PullMaskIn(pub(crate) CSiftVexprMaskIn);
// SAFETY: `CSiftVexprMaskIn` holds two raw pointers, for which all-zero bytes are valid.
unsafe impl FromZeros for PullMaskIn {}

#[derive(Debug)]
pub struct Pull {
    pub(crate) rel: *mut HostRel,
    pub(crate) snap: *mut HostSnap,
    pub(crate) spec: CSiftF2PullSpec,
    pub(crate) kinds: *const u32,
    pub(crate) key_leaf: *const bool,
    pub(crate) cx: Arena,
    pub(crate) entry_cx: Arena,
    pub(crate) part_cx: Arena,
    pub(crate) gran_cx: Arena,
    pub(crate) xids: CXidCache,
    pub(crate) prune: CSiftF2PullPrune,
    pub(crate) stats: CSiftF2PullStats,
    pub(crate) table: Option<TableScan>,
    pub(crate) place: PullPlace,
    pub(crate) granule: Granule,
    pub(crate) columns: ScanArray<PullColumn>,
    pub(crate) masks: ScanArray<Mask>,
    pub(crate) groups: ScanArray<PullGroup>,
    pub(crate) child_cursors: ScanArray<CGranVecCursor>,
    pub(crate) nchild_cur: usize,
    pub(crate) vec: ScanArray<CSiftVec>,
    pub(crate) mask_in: ScanArray<PullMaskIn>,
    pub(crate) elems: ScanArray<CSiftF2ElemStream>,
    pub(crate) chunks: ScanArray<c_int>,
    pub(crate) out: *mut CSiftF2ExtBatch,
}

// `sift_r3_rs_pull_end` frees `Pull` by deleting its PostgreSQL memory context without running Drop.
const _: () = assert!(!core::mem::needs_drop::<Pull>());

const ZERO_STATS: CSiftF2PullStats = CSiftF2PullStats {
    partitions_skipped: 0,
    parts_skipped: 0,
    granules_key_skipped: 0,
    granules_router_skipped: 0,
    cache: [0; 8],
    granules_zone_skipped: 0,
    granules_dict_skipped: 0,
    granules_bloom_skipped: 0,
    granules_skip_skipped: 0,
    granules_elem_skipped: 0,
    granules_elem_dict_skipped: 0,
    granules_elem_elided: 0,
    granules_read: 0,
    child_chunks: 0,
    child_streams_skipped: 0,
    child_dict_granules: 0,
    child_dict_sparse: 0,
    child_str_granules: 0,
    dirty_rows: 0,
    aio_batches: 0,
    aio_blocks: 0,
};

impl Pull {
    unsafe fn alloc_in_context(
        rel: *mut HostRel,
        snap: *mut HostSnap,
        spec_in: &CSiftF2PullSpec,
    ) -> Result<*mut Self, SiftError> {
        // SAFETY: creating root and child PostgreSQL memory contexts.
        let cx = unsafe { Arena::create(ptr::null_mut(), c"sift f2 pull") }?;
        let entry_cx = unsafe { Arena::create(cx.raw(), c"sift f2 pull partition") }?;
        let part_cx = unsafe { Arena::create(cx.raw(), c"sift f2 pull part") }?;
        let gran_cx = unsafe { Arena::create(cx.raw(), c"sift f2 pull granule") }?;

        let ncols = spec_in.ncols.max(0) as usize;
        let nmasks = spec_in.nmasks.max(0) as usize;
        let ngroups = spec_in.ngroups.max(0) as usize;
        let nchunks = 2 + ngroups + ncols + nmasks + ngroups * SIFT_F2_PULL_MAX_CHILD;

        let mut spec = *spec_in;
        // SAFETY: `spec_in` arrays match their counts.
        unsafe {
            spec.col = cx.dup_slice(spec_in.col, spec_in.ncols)?;
            spec.mask = cx.dup_slice(spec_in.mask, spec_in.nmasks)?;
            spec.group = cx.dup_slice(spec_in.group, spec_in.ngroups)?;
        }

        unsafe fn init_spec_array<T: FromZeros, S: Copy>(
            cx: Arena,
            src: *const S,
            n: usize,
            set: impl Fn(&mut T, S),
        ) -> Result<ScanArray<T>, SiftError> {
            // SAFETY: `cx` outlives `Pull` and `src` holds `n` items.
            unsafe {
                let mut arr = ScanArray::<T>::zeroed_in(cx.mcxt(), n)?;
                for (dst, &item) in arr.iter_mut().zip(opt_slice(src, n)) {
                    set(dst, item);
                }
                Ok(arr)
            }
        }
        // SAFETY: `cx` outlives `Pull` and `spec` arrays hold their respective counts.
        let columns = unsafe { init_spec_array::<PullColumn, _>(cx, spec.col, ncols, |d, s| d.spec = s) }?;
        let masks = unsafe { init_spec_array::<Mask, _>(cx, spec.mask, nmasks, |d, s| d.spec = s) }?;
        let groups = unsafe { init_spec_array::<PullGroup, _>(cx, spec.group, ngroups, |d, s| d.spec = s) }?;
        // SAFETY: `cx` outlives `Pull`.
        let child_cursors =
            unsafe { ScanArray::<CGranVecCursor>::zeroed_in(cx.mcxt(), ngroups.max(1) * SIFT_F2_PULL_MAX_CHILD) }?;
        // SAFETY: `cx` outlives `Pull`.
        let vec = unsafe { ScanArray::<CSiftVec>::zeroed_in(cx.mcxt(), ncols.max(1)) }?;
        // SAFETY: `cx` outlives `Pull`.
        let mask_in = unsafe { ScanArray::<PullMaskIn>::zeroed_in(cx.mcxt(), nmasks.max(1)) }?;
        // SAFETY: `cx` outlives `Pull`.
        let elems = unsafe { ScanArray::<CSiftF2ElemStream>::zeroed_in(cx.mcxt(), ngroups.max(1)) }?;
        // SAFETY: `cx` outlives `Pull`.
        let chunks = unsafe { ScanArray::<c_int>::zeroed_in(cx.mcxt(), nchunks) }?;
        let out = cx.alloc_zeroed::<CSiftF2ExtBatch>(1)?;
        let unit_desc =
            cx.alloc_aligned(size_of::<CSiftPartDesc>(), align_of::<CSiftPartDesc>(), true)?.cast::<CSiftPartDesc>();

        let mut place = PullPlace::new_zeroed();
        place.unit_desc = unit_desc;

        let pull = Self {
            rel,
            snap,
            spec,
            kinds: ptr::null(),
            key_leaf: ptr::null(),
            cx,
            entry_cx,
            part_cx,
            gran_cx,
            xids: CXidCache::new_zeroed(),
            prune: CSiftF2PullPrune::new_zeroed(),
            stats: ZERO_STATS,
            table: None,
            place,
            granule: Granule::new_zeroed(),
            columns,
            masks,
            groups,
            child_cursors,
            nchild_cur: 0,
            vec,
            mask_in,
            elems,
            chunks,
            out,
        };
        let p = cx.alloc_val(pull)?;
        // SAFETY: `p` is placed at its final address in `cx` and will not move.
        unsafe { sift_f2as_pg_xid_cache_init(ptr::addr_of_mut!((*p).xids).cast(), snap) };
        Ok(p)
    }

    pub(crate) fn init_vectors(&mut self) -> Result<(), SiftError> {
        let cx = self.cx;
        let kinds = self.kinds;
        for (i, col) in self.columns.iter_mut().enumerate() {
            let cs = col.spec;
            let es = vec_cell_size(cs.vec_type);
            let data = SinkCells::alloc(&cx, VEC_LEN, es, false)?;
            let val = cx.alloc_zeroed::<u64>(VEC_WORDS)?;
            col.valid = val;
            // SAFETY: `data` and `val` are allocated in `cx` for `VEC_LEN` rows.
            self.vec[i] = unsafe {
                CSiftVec::from_parts(CSiftVecParts {
                    data: data.as_ptr().cast(),
                    valid: val,
                    nan: ptr::null(),
                    len: 0,
                    all_valid: false,
                    dense: false,
                    sel: ptr::null_mut(),
                    r#type: cs.vec_type,
                    scale: cs.scale,
                    dict: ptr::null(),
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                })
            }
            .unwrap_or_else(|_| CSiftVec::empty_typed(cs.vec_type));
            if cs.nan {
                col.nan = cx.alloc_zeroed::<u64>(VEC_WORDS)?;
            }
            if cs.vec_type == SVEC_STRVIEW && !cs.jtype && !kinds.is_null() && cs.leaf >= 0 {
                // SAFETY: `kinds` has one entry per leaf of the relation.
                let k = unsafe { *kinds.add(cs.leaf as usize) };
                if k == SIFT_CELL_INT {
                    let bools = SinkCells::alloc(&cx, VEC_LEN, size_of::<i64>(), false)?;
                    col.bools = bools.as_ptr().cast();
                }
            }
        }
        for mask in self.masks.iter_mut() {
            mask.bits = cx.alloc_zeroed::<u64>(VEC_WORDS)?;
        }
        Ok(())
    }

    pub(crate) fn close_cursors(&mut self) -> Result<(), SiftError> {
        for col in self.columns.iter_mut() {
            if col.cursor_open {
                col.cursor_open = false;
                // SAFETY: `col.cursor` was opened by `sift_f2as_pg_vec_cursor_open`.
                unsafe { call_eb(|eb| sift_f2as_pg_vec_cursor_close(ptr::from_mut(&mut col.cursor).cast(), eb)) }?;
            }
        }
        let ncc = self.nchild_cur;
        self.nchild_cur = 0;
        for cur in self.child_cursors.iter_mut().take(ncc) {
            // SAFETY: `cur` was opened by `sift_f2as_pg_vec_cursor_open`.
            unsafe { call_eb(|eb| sift_f2as_pg_vec_cursor_close(ptr::from_mut(cur).cast(), eb)) }?;
        }
        for mask in self.masks.iter_mut() {
            if mask.cursor_open {
                mask.cursor_open = false;
                // SAFETY: `mask.cursor` was opened by `sift_f2as_pg_vec_cursor_open`.
                unsafe { call_eb(|eb| sift_f2as_pg_vec_cursor_close(ptr::from_mut(&mut mask.cursor).cast(), eb)) }?;
            }
        }
        Ok(())
    }

    pub(crate) fn release_pin(&mut self) -> Result<(), SiftError> {
        let pin = self.place.pin;
        if !pin.is_null() {
            self.place.pin = ptr::null_mut();
            // SAFETY: `pin` was returned by `sift_f2as_pg_pin_open`.
            unsafe { call_eb(|eb| sift_f2as_pg_pin_unhold(pin, eb)) }?;
        }
        Ok(())
    }

    pub(crate) fn reset_granule(&mut self) -> Result<(), SiftError> {
        self.close_cursors()?;
        // SAFETY: all granule-scoped pointers are cleared below before any future read.
        unsafe { self.gran_cx.reset() }?;
        self.granule.gcx_gen = LAST_GCX_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        self.granule.n = 0;
        self.granule.next = 0;
        self.granule.rb = ptr::null_mut();
        self.granule.slab_visible = false;
        self.granule.changes = ptr::null();
        self.granule.tids = ptr::null();
        self.granule.live = ptr::null_mut();
        self.granule.poison = ptr::null_mut();
        for gr in self.groups.iter_mut() {
            gr.reset_granule();
        }
        for es in self.elems.iter_mut() {
            *es = CSiftF2ElemStream::new_zeroed();
        }
        for (col, v) in self.columns.iter_mut().zip(self.vec.iter_mut()) {
            col.xtag = ptr::null_mut();
            v.clear_dict();
        }
        Ok(())
    }

    pub(crate) fn poison_granule(&mut self) {
        let words = (self.granule.n as usize).div_ceil(64);
        if !self.granule.poison.is_null() && words > 0 {
            // SAFETY: `granule.poison` has at least `words` u64s allocated in `gran_cx`.
            unsafe { opt_slice_mut(self.granule.poison, words) }.fill(u64::MAX);
        }
    }

    pub(crate) fn zero_layout(&self) -> Result<CSiftArrayLayout, SiftError> {
        let n = self.granule.n;
        let zeros = self.gran_cx.alloc_zeroed::<u32>((n as usize) + 2)?;
        Ok(CSiftArrayLayout { n_parents: n, n_elems: 0, block_elem_off: zeros, lengths: zeros, offsets: zeros })
    }

    pub(crate) fn no_layout(&mut self, g: usize) -> Result<(), SiftError> {
        let n = self.granule.n as usize;
        let lay = self.zero_layout()?;
        let doc_valid = self.gran_cx.alloc_zeroed::<u64>(n.div_ceil(64) + 1)?;
        let gr = &mut self.groups[g];
        gr.has_layout = false;
        gr.lay = lay;
        gr.n_elems = 0;
        gr.doc_valid = doc_valid;
        self.empty_children(g)?;
        self.poison_granule();
        Ok(())
    }

    pub(crate) fn unholdable(&mut self) -> Result<(), SiftError> {
        if self.groups.is_empty() {
            // SAFETY: raises a formatted PostgreSQL error through `eb`.
            return unsafe {
                call_eb(|eb| {
                    sift_f2as_pg_err_raise(
                        0,
                        ptr::null_mut(),
                        0,
                        c"a column of the index holds a value its vector cannot".as_ptr(),
                        c"Read the column through a scan that decodes exceptions.".as_ptr(),
                        eb,
                    );
                })
            };
        }
        self.poison_granule();
        Ok(())
    }

    pub(crate) fn nan_reset(&mut self, i: usize) {
        self.vec[i].clear_nan();
        let nan_p = self.columns[i].nan;
        if !nan_p.is_null() {
            // SAFETY: `nan_p` holds `VEC_WORDS` u64s allocated in `cx`.
            unsafe { opt_slice_mut(nan_p, VEC_WORDS) }.fill(0);
        }
    }

    pub(crate) fn put_nan(&mut self, i: usize, j: u32, isnull: bool, tag: u8) {
        let nan_p = self.columns[i].nan;
        if nan_p.is_null() {
            return;
        }
        let word = (j >> 6) as usize;
        let bit = 1u64 << (j & 63);
        // SAFETY: `nan_p` holds `VEC_WORDS` u64s and `j < VEC_LEN`.
        let words = unsafe { opt_slice_mut(nan_p, VEC_WORDS) };
        if isnull && tag == SIFT_COLTAG_UNSURE {
            words[word] |= bit;
            let v = &mut self.vec[i];
            // SAFETY: `nan_p` holds `VEC_WORDS` u64s in `cx`.
            if let Ok(next) = unsafe { CSiftVec::from_parts(CSiftVecParts { nan: nan_p, ..v.parts() }) } {
                *v = next;
            }
        } else {
            words[word] &= !bit;
        }
    }

    pub(crate) unsafe fn end(&mut self, err: *mut SiftErrBuf) {
        // SAFETY: `err` is a valid error buffer from the FFI boundary.
        unsafe {
            if let Err(e) = self.close_cursors() {
                let _ = result_to_status(err, Err(e));
            }
            if let Err(e) = self.release_pin() {
                let _ = result_to_status(err, Err(e));
            }
            if let Err(e) = self.table_end() {
                let _ = result_to_status(err, Err(e));
            }
        }
    }
}

unsafe fn pull_begin_with(
    rel: *mut HostRel,
    snap: *mut HostSnap,
    spec: *const CSiftF2PullSpec,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
    init: impl FnOnce(&mut Pull) -> Result<(), SiftError>,
) -> SiftStatus {
    // SAFETY: `rel`, `snap`, `spec`, `out`, `err` are valid host pointers from the entry point.
    unsafe {
        let res = (|| -> Result<*mut c_void, SiftError> {
            let p = Pull::alloc_in_context(rel, snap, &*spec)?;
            let pull = &mut *p;
            let _mcxt = pull.cx.switch();
            let init_res = init(pull);
            drop(_mcxt);
            init_res?;
            pull.init_vectors()?;
            Ok(p.cast())
        })();
        match res {
            Ok(p) => finish_out(out, err, p),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}

pub unsafe fn sift_r3_rs_pull_begin(
    rel: *mut HostRel,
    snap: *mut HostSnap,
    spec: *const CSiftF2PullSpec,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `rel`, `snap`, `spec`, `out`, `err` are valid host pointers from the entry point.
    unsafe {
        pull_begin_with(rel, snap, spec, out, err, |pull| {
            if sift_f2as_pg_rel_kind(rel) == RELKIND_INDEX as c_char {
                pull.begin_index(false, ptr::null())
            } else {
                pull.begin_table()
            }
        })
    }
}

pub unsafe fn sift_r3_rs_pull_begin_units(
    index: *mut HostRel,
    snap: *mut HostSnap,
    spec: *const CSiftF2PullSpec,
    staged: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `index`, `snap`, `spec`, `staged`, `out`, `err` are valid host pointers.
    unsafe { pull_begin_with(index, snap, spec, out, err, |pull| pull.begin_index(true, staged.cast())) }
}

pub unsafe fn sift_f2_pull_stats(p: *const c_void) -> *const c_void {
    if p.is_null() {
        return ptr::null();
    }
    // SAFETY: `p` is a live `Pull` created by `sift_r3_rs_pull_begin*`.
    unsafe { ptr::from_ref(&(*p.cast::<Pull>()).stats).cast() }
}

pub unsafe fn sift_r3_rs_pull_end(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    if p.is_null() {
        return err_status(err);
    }
    // SAFETY: `p` is a live `Pull` owned by its context `cx`, which is deleted last.
    unsafe {
        let pull = &mut *p.cast::<Pull>();
        let cx = pull.cx.raw();
        pull.end(err);
        sift_r3_pg_cache_delete_context(cx, err);
        err_status(err)
    }
}

pub unsafe fn sift_r3_rs_pull_unit(
    p: *mut c_void,
    ref_p: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is a live `Pull` and `ref_p` points to a valid `CSiftParPartRef`.
    unsafe { result_to_status(err, (*p.cast::<Pull>()).set_unit(&*ref_p.cast(), first, n)) }
}

pub unsafe fn sift_r3_rs_pull_next(
    p: *mut c_void,
    out: *mut *const CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is a live `Pull`.
    unsafe {
        match (*p.cast::<Pull>()).next_batch() {
            Ok(v) => finish_out(out, err, v),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}

pub unsafe fn sift_r3_rs_pull_payload(
    p: *mut c_void,
    i: c_int,
    row: u16,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is a live `Pull` and `len` is a valid out pointer.
    unsafe {
        match (*p.cast::<Pull>()).payload(i, row, &mut *len) {
            Ok(v) => finish_out(out, err, v),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}

pub unsafe fn sift_r3_rs_pull_tag(p: *mut u8, i: c_int, row: u16, out: *mut u8, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `p` is a live `Pull`.
    unsafe {
        match (*p.cast::<Pull>()).tag(i, row) {
            Ok(v) => finish_out(out, err, v),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}
