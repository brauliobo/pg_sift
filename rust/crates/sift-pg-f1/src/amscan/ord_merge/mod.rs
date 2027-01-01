use crate::abi::src::SiftColSourceC;
use crate::amscan::{GBUF_SIZE, SIFT_CGORD_STR_MAX, SiftOrdBoundC, gbuf_register};
use crate::amscan::{SIFT_GORD_EXACT, SIFT_GORD_UNKNOWN, tid_to_key_d};
use crate::common::pg_alloc_aligned;
use crate::scan::gorder::{
    OrdSource, sift_rs_col_gorder_clean, sift_rs_col_gorder_exact, sift_rs_col_gorder_open, sift_rs_col_gorder_values,
};
use crate::scan::{SIFT_CGORD_ROWS, SiftCGOrdCutsC, SiftCGOrdWantC};
use crate::seg::SiftCGOrdBufC;
use crate::wbuf::cache_create_context_try;
use core::ffi::{c_int, c_void};
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use sift_abi::HostMemCtx;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::guard::{free_opt, opt_slice};
use sift_pg_base::pg::{McxtOps, McxtRef, PgVec};
use sift_pg_base::zero::FromZeros;
const GORD_HEAD_MIN: u32 = 32;
const GBUF_KEEP: usize = 64;
static GBUF_CX: AtomicPtr<HostMemCtx> = AtomicPtr::new(ptr::null_mut());
static GBUF_SPARE: [AtomicPtr<SiftCGOrdBufC>; GBUF_KEEP] = [const { AtomicPtr::new(ptr::null_mut()) }; GBUF_KEEP];
static NGBUF_SPARE: AtomicUsize = AtomicUsize::new(0);
static GBUF_USED: AtomicU64 = AtomicU64::new(0);
static GBUF_REGISTERED: AtomicBool = AtomicBool::new(false);
pub fn sift_rs_gbuf_oldest() -> u64 {
    if NGBUF_SPARE.load(Ordering::Relaxed) > 0 { GBUF_USED.load(Ordering::Relaxed) } else { u64::MAX }
}
fn gbuf_spare() -> Option<NonNull<SiftCGOrdBufC>> {
    let n = NGBUF_SPARE.load(Ordering::Relaxed);
    if n == 0 {
        return None;
    }
    NGBUF_SPARE.store(n - 1, Ordering::Relaxed);
    NonNull::new(GBUF_SPARE[n - 1].swap(ptr::null_mut(), Ordering::Relaxed))
}
pub fn sift_rs_gbuf_evict() -> bool {
    // SAFETY: a spare buffer has no owner.
    gbuf_spare().map(|b| unsafe { free_opt(b.as_ptr()) }).is_some()
}
/// A decode buffer of one cursor. Drop hands it to the spare buffers of the backend.
#[repr(transparent)]
pub(super) struct GBuf(NonNull<SiftCGOrdBufC>);
impl GBuf {
    fn take() -> Result<Self, SiftError> {
        let b = match gbuf_spare() {
            Some(b) => b,
            None => {
                let mut cx = GBUF_CX.load(Ordering::Relaxed);
                if cx.is_null() {
                    // SAFETY: the name is a static string.
                    cx = cache_create_context_try(c"sift cache cursors")?.as_ptr();
                    GBUF_CX.store(cx, Ordering::Relaxed);
                }
                // SAFETY: the context of the cursor buffers lives as long as the backend.
                let raw = unsafe { pg_alloc_aligned(cx.as_ref(), GBUF_SIZE, 8, false)? };
                NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("null host allocation"))?
            }
        };
        let mut buf = Self(b);
        buf.forget();
        buf.desc = false;
        buf.stored = false;
        Ok(buf)
    }
    fn forget(&mut self) {
        self.at = u32::MAX;
        self.cm = 0;
        self.rows = 0;
        self.kfrom = 0;
        self.kn = 0;
        self.afrom = 0;
        self.an = 0;
        self.compact = false;
    }
}
impl Deref for GBuf {
    type Target = SiftCGOrdBufC;
    fn deref(&self) -> &SiftCGOrdBufC {
        // SAFETY: this owner alone holds the buffer.
        unsafe { self.0.as_ref() }
    }
}
impl DerefMut for GBuf {
    fn deref_mut(&mut self) -> &mut SiftCGOrdBufC {
        // SAFETY: this owner alone holds the buffer.
        unsafe { self.0.as_mut() }
    }
}
impl Drop for GBuf {
    fn drop(&mut self) {
        let n = NGBUF_SPARE.load(Ordering::Relaxed);
        if n >= GBUF_KEEP {
            // SAFETY: the buffer has no other owner.
            unsafe { free_opt(self.0.as_ptr()) };
            return;
        }
        if !GBUF_REGISTERED.swap(true, Ordering::Relaxed) {
            gbuf_register();
        }
        GBUF_SPARE[n].store(self.0.as_ptr(), Ordering::Relaxed);
        NGBUF_SPARE.store(n + 1, Ordering::Relaxed);
        GBUF_USED.store(crate::host::sift_cache_tick(), Ordering::Relaxed);
    }
}
#[derive(Copy, Clone, Debug)]
pub(crate) struct OrdPend {
    pub tid: u64,
    pub key: i64,
    pub check: bool,
    cur: usize,
}
pub(super) struct MergeHead {
    src: NonNull<SiftColSourceC>,
    leaf: c_int,
    desc: bool,
    nulls_first: bool,
    bounded: bool,
    collid: u32,
    far: i64,
    head: u32,
    short_: bool,
}
impl MergeHead {
    fn src(&self) -> &SiftColSourceC {
        // SAFETY: the source outlives the merge (`OrdMerge::open`).
        unsafe { self.src.as_ref() }
    }
    fn src_mut(&mut self) -> &mut SiftColSourceC {
        // SAFETY: as above, and the merge is borrowed exclusively.
        unsafe { self.src.as_mut() }
    }
    fn source(&self, i: c_int) -> OrdSource<'_> {
        // SAFETY: `i` is a source of the open order, and the merge uses one of them at a time.
        unsafe { OrdSource::of(self.src(), i, self.leaf) }
    }
    /// The first position in `vs..ve` of source `i` at `key`, or after it.
    #[allow(clippy::too_many_arguments)]
    fn seek(
        &self,
        i: c_int,
        vs: u32,
        ve: u32,
        key: i64,
        after: bool,
        keep: Option<&mut SiftCGOrdBufC>,
    ) -> Result<u32, SiftError> {
        self.source(i).seek(vs, ve, key, after, keep)
    }
    fn exact(&mut self, i: c_int, key: u64) -> Result<c_int, SiftError> {
        // SAFETY: the source is open.
        unsafe { sift_rs_col_gorder_exact(self.src_mut(), i, key) }
    }
}
pub(super) struct Cur {
    src: c_int,
    entries: u32,
    values: u32,
    vs: u32,
    ve: u32,
    rvs: u32,
    rve: u32,
    ns: u32,
    ne: u32,
    sk: u32,
    region: c_int,
    pos: u32,
    end: u32,
    gs: u32,
    ge: u32,
    ends: bool,
    lazy: bool,
    gm: bool,
    gnull: bool,
    ngrp: u32,
    gnext: u32,
    gskip: u32,
    gval: i64,
    cuts: SiftCGOrdCutsC,
    have: bool,
    cls: c_int,
    k: i64,
    tid: u64,
    slen: u32,
    skey: i64,
    clean: i8,
    buf: Option<GBuf>,
    str_buf: [u8; SIFT_CGORD_STR_MAX],
}
sift_pg_base::from_zeros!(Cur);
impl Cur {
    fn buf(&self) -> Result<&GBuf, SiftError> {
        self.buf.as_ref().ok_or_else(|| SiftError::invariant("a cursor without its buffer"))
    }
    fn buf_mut(&mut self) -> Result<&mut GBuf, SiftError> {
        self.buf.as_mut().ok_or_else(|| SiftError::invariant("a cursor without its buffer"))
    }
    fn text(&self) -> &[u8] {
        &self.str_buf[..self.slen as usize]
    }
}
#[derive(Copy, Clone, PartialEq)]
struct Given {
    cls: c_int,
    key: i64,
    tid: u64,
}
impl Cur {
    /// The address and the key of the entry at `p`, and whether its chunk keeps no key.
    pub(super) fn peek(&mut self, h: &MergeHead, p: u32) -> Result<(u64, i64, bool), SiftError> {
        if !addr_ok(self.buf()?, p) {
            self.fill_rows(h, p, u32::MAX)?;
        }
        let buf = self.buf()?;
        let at = (p - buf.at) as usize;
        Ok((buf.addr[at], if buf.compact { 0 } else { buf.key[at] }, buf.compact))
    }
}
/// The entries of the sources of a column, merged in the order of its key.
pub(crate) struct OrdMerge<'cx> {
    h: MergeHead,
    cxt: McxtRef<'cx>,
    grouped: c_int,
    iin: u32,
    in_arr: &'cx [i64],
    cur: &'cx mut [Cur],
    ncur: usize,
    started: bool,
    prev: Option<usize>,
    runner: Option<usize>,
    tree: &'cx mut [c_int],
    ends: bool,
    gm: bool,
    pend: ManuallyDrop<PgVec<'cx, OrdPend>>,
    repeat: bool,
    last: Option<Given>,
    last_len: u32,
    last_str: [u8; SIFT_CGORD_STR_MAX],
}
/// Gives the buffers back when the context of the merge goes.
unsafe extern "C" fn release_buffers(arg: *mut c_void) {
    // SAFETY: registered with this merge, whose context still holds it and has no borrow of it left.
    let merge = unsafe { &mut *arg.cast::<OrdMerge<'static>>() };
    merge.cur[..merge.ncur].iter_mut().for_each(|c| c.buf = None);
}
fn addr_ok(b: &SiftCGOrdBufC, p: u32) -> bool {
    p.wrapping_sub(b.at).wrapping_sub(b.afrom) < b.an
}
impl Cur {
    fn fill(&mut self, h: &MergeHead, p: u32) -> Result<(), SiftError> {
        let (src, gm) = (self.src, self.gm);
        let buf = self.buf_mut()?;
        let rows = if gm {
            u32::MAX
        } else if p.wrapping_sub(buf.at) < buf.rows {
            buf.an.saturating_mul(2).max(h.head)
        } else {
            h.head
        };
        h.source(src).head(p, rows, buf)
    }
    fn fill_rows(&mut self, h: &MergeHead, p: u32, rows: u32) -> Result<(), SiftError> {
        let src = self.src;
        h.source(src).head(p, rows, self.buf_mut()?)
    }
    /// The key and the address of the entry at `p`.
    fn at(&mut self, h: &MergeHead, p: u32) -> Result<(i64, u64), SiftError> {
        let buf = self.buf()?;
        if !addr_ok(buf, p) || (!self.gm && p.wrapping_sub(buf.at).wrapping_sub(buf.kfrom) >= buf.kn) {
            self.fill(h, p)?;
        }
        let buf = self.buf()?;
        let at = (p - buf.at) as usize;
        Ok((buf.key[at], buf.addr[at]))
    }
    /// Steps to the run of equal keys that ends at `ge`, for a descending scan.
    fn group(&mut self, h: &MergeHead) -> Result<bool, SiftError> {
        if self.ge <= self.vs {
            return Ok(false);
        }
        let (k, _) = self.at(h, self.ge - 1)?;
        if self.lazy && k < h.far {
            self.vs = self.ge;
            self.lazy = false;
            return Ok(false);
        }
        self.gs = self.ge - 1;
        while self.gs > self.vs && self.at(h, self.gs - 1)?.0 == k {
            self.gs -= 1;
        }
        self.pos = self.gs;
        Ok(true)
    }
    fn cut(&self, h: &MergeHead, nulls: bool) -> bool {
        self.ends
            && if nulls {
                self.cuts.null_cut
            } else if h.desc {
                self.cuts.lo_cut && self.vs <= self.cuts.lo
            } else {
                self.cuts.hi_cut && self.ve >= self.cuts.hi
            }
    }
    fn enter(&mut self, h: &MergeHead) -> Result<(), SiftError> {
        if (self.region == 0) == h.nulls_first {
            self.pos = if h.bounded { 0 } else { self.ns };
            self.end = if h.bounded { 0 } else { self.ne };
        } else if h.desc {
            self.ge = self.ve;
            self.end = if self.group(h)? { self.ge } else { 0 };
            self.pos = if self.end == 0 { 0 } else { self.gs };
        } else {
            self.pos = self.vs;
            self.end = self.ve;
        }
        Ok(())
    }
    fn load_str(&mut self, h: &MergeHead, k: i64) -> Result<(), SiftError> {
        if self.skey == k {
            return Ok(());
        }
        let s = h.source(self.src).string(k)?;
        self.str_buf[..s.len()].copy_from_slice(s);
        self.slen = s.len() as u32;
        self.skey = k;
        Ok(())
    }
    fn next(&mut self, h: &mut MergeHead) -> Result<(), SiftError> {
        if self.gm {
            return self.group_next(h);
        }
        loop {
            if self.region >= 2 {
                self.have = false;
                return Ok(());
            }
            let nulls = (self.region == 0) == h.nulls_first;
            if self.pos < self.end {
                let p = self.pos;
                self.pos += 1;
                let (k, a) = self.at(h, p)?;
                if self.lazy && !nulls && !h.desc && k > h.far {
                    self.pos -= 1;
                    self.end = self.pos;
                    self.ve = self.pos;
                    self.lazy = false;
                    continue;
                }
                self.have = true;
                self.cls = if nulls { if h.nulls_first { 0 } else { 2 } } else { 1 };
                self.k = if nulls { 0 } else { k };
                self.tid = a;
                if h.collid != 0 && !nulls {
                    self.load_str(h, k)?;
                }
                return Ok(());
            }
            if !nulls && h.desc && self.end > 0 {
                self.ge = self.gs;
                if self.group(h)? {
                    self.end = self.ge;
                    continue;
                }
            }
            if self.cut(h, nulls) {
                h.short_ = true;
                self.region = 2;
                continue;
            }
            self.region += 1;
            if self.region < 2 {
                self.enter(h)?;
            }
        }
    }
    fn start(&mut self, h: &mut MergeHead) -> Result<(), SiftError> {
        self.region = 0;
        self.have = false;
        if self.gm {
            self.gnext = self.gskip;
            self.pos = 0;
            self.end = 0;
            self.ns = 0;
            self.ne = 0;
            self.gnull = true;
            return self.group_next(h);
        }
        self.enter(h)?;
        self.next(h)
    }
    fn window(&mut self, h: &MergeHead, b: Option<&SiftOrdBoundC>) -> Result<(), SiftError> {
        let b = b.filter(|_| h.bounded);
        let lo = b.filter(|b| b.has_lo).map(|b| b.lo);
        let hi = b.filter(|b| b.has_hi).map(|b| b.hi);
        self.lazy = !self.ends && if h.desc { lo.is_some() } else { hi.is_some() };
        let (src, rvs, rve) = (self.src, self.rvs, self.rve);
        self.vs = match lo.filter(|_| !(self.lazy && h.desc)) {
            Some(lo) => h.seek(src, rvs, rve, lo, false, self.buf.as_deref_mut().filter(|_| !h.desc))?,
            None => rvs,
        };
        self.ve = match hi.filter(|_| !(self.lazy && !h.desc)) {
            Some(hi) => h.seek(src, rvs, rve, hi, true, self.buf.as_deref_mut().filter(|_| h.desc))?,
            None => rve,
        };
        Ok(())
    }
    /// Finds the window of a text range by the ranks of its bounds.
    fn text_window(&mut self, h: &MergeHead, b: &SiftOrdBoundC) -> Result<(), SiftError> {
        let (i, rvs, rve) = (self.src, self.rvs, self.rve);
        // SAFETY: the bound holds strings of these lengths.
        let (lo, hi) = unsafe {
            (opt_slice(b.slo.cast::<u8>(), b.slolen as usize), opt_slice(b.shi.cast::<u8>(), b.shilen as usize))
        };
        let seek = |keep: Option<&mut SiftCGOrdBufC>, s: &[u8], after| {
            let rank = h.source(i).str_rank(s, after)?;
            h.seek(i, rvs, rve, i64::from(rank), false, keep)
        };
        self.vs = match b.has_lo {
            true => seek(self.buf.as_deref_mut().filter(|_| !h.desc), lo, b.slo_excl)?,
            false => rvs,
        };
        self.ve = match b.has_hi {
            true => seek(self.buf.as_deref_mut().filter(|_| h.desc), hi, !b.shi_excl)?,
            false => rve,
        };
        Ok(())
    }
}
/// What an ordered merge reads: the leaf, the rows it is asked for and the order.
pub(crate) struct OrdSpec {
    pub leaf: c_int,
    pub rows: u32,
    pub desc: bool,
    pub nulls_first: bool,
    pub collid: u32,
}
/// One entry of the merged order.
#[derive(Copy, Clone)]
pub(crate) struct OrdEntry {
    pub key: i64,
    pub isnull: bool,
    pub tid: CItemPointerData,
    pub src: c_int,
}
impl<'cx> OrdMerge<'cx> {
    /// Opens the merge in `cx`, which takes it down on reset, or `None` when the sources keep no order of the leaf.
    /// `prev` hands over its buffers.
    ///
    /// # Safety
    /// `src` outlives the merge, and nothing holds a borrow of it while a method of the merge runs.
    pub(crate) unsafe fn open(
        mut prev: Option<&mut OrdMerge<'_>>,
        src: &mut SiftColSourceC,
        spec: &OrdSpec,
        b: Option<&SiftOrdBoundC>,
        cx: McxtRef<'cx>,
    ) -> Result<Option<&'cx mut Self>, SiftError> {
        let OrdSpec { leaf, rows, desc, nulls_first, collid } = *spec;
        let want = SiftCGOrdWantC {
            rows,
            desc,
            pad_5: u8::from(nulls_first),
            has_lo: collid == 0 && b.is_some_and(|b| b.has_lo),
            has_hi: collid == 0 && b.is_some_and(|b| b.has_hi),
            lo: b.map_or(0, |b| b.lo),
            hi: b.map_or(0, |b| b.hi),
            bygroup: b.is_none(),
            pad_25: [0; 7],
        };
        let npin = b.map_or(0, |b| b.npin.max(0) as usize);
        let pins = b.map_or((&[][..], &[][..]), |b| (&b.pinleaf[..npin], &b.pinval[..npin]));
        // SAFETY: the source is open.
        let opened = unsafe { sift_rs_col_gorder_open(src, leaf, rows, pins, collid, Some(&want))? };
        let Some((n, grouped)) = opened else { return Ok(None) };
        let in_arr: &[i64] = match b {
            // SAFETY: the bound holds `nin` values.
            Some(b) if collid == 0 && b.nin > 1 => cx.alloc_slice(unsafe { opt_slice(b.in_arr, b.nin as usize) })?,
            _ => &[],
        };
        let bounded = b.is_some_and(|b| b.has_lo || b.has_hi);
        let far = b.map_or(0, |b| if desc { b.lo } else { b.hi });
        let src_ptr = NonNull::from(&mut *src);
        let h = MergeHead { src: src_ptr, leaf, desc, nulls_first, bounded, collid, far, head: 0, short_: false };
        let merge = cx.alloc(Self {
            h,
            cxt: cx,
            grouped,
            iin: 0,
            in_arr,
            cur: cx.alloc_zeroed_slice(n.max(1) as usize)?,
            ncur: 0,
            started: false,
            prev: None,
            runner: None,
            tree: &mut [],
            ends: false,
            gm: false,
            pend: ManuallyDrop::new(PgVec::new_in(cx)),
            repeat: false,
            last: None,
            last_len: 0,
            last_str: [0; SIFT_CGORD_STR_MAX],
        })?;
        // SAFETY: the merge stays in this context, which runs the callback before it frees it.
        unsafe { cx.on_reset(release_buffers, ptr::from_mut(merge).cast())? };
        for i in 0..n {
            merge.add(i, prev.as_deref_mut(), b)?;
        }
        if !merge.in_arr.is_empty() {
            merge.in_window(0)?;
        }
        let share = match merge.ncur as u32 {
            0 => 0,
            ncur => 5u32.saturating_mul(rows) / (4 * ncur),
        };
        merge.h.head = GORD_HEAD_MIN.max(SIFT_CGORD_ROWS.min(share));
        Ok(Some(merge))
    }
    /// Adds a cursor on source `i`, unless it has no entry in the range.
    fn add(&mut self, i: c_int, prev: Option<&mut OrdMerge<'_>>, b: Option<&SiftOrdBoundC>) -> Result<(), SiftError> {
        let Self { h, cur, ncur, in_arr, gm, ends, .. } = self;
        let (desc, collid) = (h.desc, h.collid);
        let Some((entries, values)) = h.source(i).info()?.filter(|(entries, _)| *entries != 0) else {
            return Ok(());
        };
        let c = &mut cur[*ncur];
        *c = <Cur as FromZeros>::new_zeroed();
        (c.src, c.entries, c.values, c.skey) = (i, entries, values, -1);
        let mut buf = GBuf::take()?;
        buf.desc = desc;
        c.buf = Some(buf);
        *ncur += 1;
        let listed = (b.is_none() && collid == 0 && h.src().galeaf1 != 0).then(|| h.source(i).groups()).flatten();
        if let Some(ngrp) = listed {
            (c.ngrp, c.gm) = (ngrp, true);
            *gm = true;
            return Ok(());
        }
        let source = h.source(i);
        let cuts = source.cuts();
        (c.ends, c.cuts) = (cuts.is_some(), cuts.unwrap_or_default());
        (c.rvs, c.rve, c.ns, c.ne) = source.range()?;
        *ends |= c.ends;
        match b {
            Some(b) if h.bounded && collid != 0 => c.text_window(h, b)?,
            _ if in_arr.is_empty() => c.window(h, b)?,
            _ => {}
        }
        let bad_range = h.bounded && collid == 0 && b.is_some_and(|b| b.has_lo && b.has_hi && b.lo > b.hi);
        if in_arr.is_empty() && (bad_range || (c.vs >= c.ve && (h.bounded || c.ns >= c.ne))) {
            h.short_ |= !bad_range && (c.cut(h, false) || (!h.bounded && c.cut(h, true)));
            *ncur -= 1;
            c.buf = None;
            return Ok(());
        }
        let held = prev.and_then(|p| p.cur[..p.ncur].iter_mut().find(|pc| pc.src == i && pc.buf.is_some()));
        if let Some(mut buf) = held.and_then(|pc| pc.buf.take()) {
            buf.desc = desc;
            if !buf.stored {
                buf.forget();
            }
            c.buf = Some(buf);
        }
        Ok(())
    }
    /// Moves the cursors to the `j`-th value of the IN list, in the order of the scan.
    fn in_window(&mut self, j: u32) -> Result<(), SiftError> {
        let at = if self.h.desc { self.in_arr.len() as u32 - 1 - j } else { j };
        let v = self.in_arr[at as usize];
        let mut b = <SiftOrdBoundC as FromZeros>::new_zeroed();
        (b.has_lo, b.has_hi, b.lo, b.hi) = (true, true, v, v);
        self.iin = j;
        self.h.far = v;
        let h = &self.h;
        self.cur[..self.ncur].iter_mut().try_for_each(|c| c.window(h, Some(&b)))
    }
    fn in_advance(&mut self) -> Result<bool, SiftError> {
        if self.iin as usize + 1 >= self.in_arr.len() {
            return Ok(false);
        }
        self.in_window(self.iin + 1)?;
        self.start()?;
        self.prev = None;
        self.runner = None;
        Ok(true)
    }
    fn start(&mut self) -> Result<(), SiftError> {
        let h = &mut self.h;
        self.cur[..self.ncur].iter_mut().try_for_each(|c| c.start(h))
    }
    /// Moves cursor `at` past its entry.
    fn advance(&mut self, at: usize) -> Result<(), SiftError> {
        self.cur[at].next(&mut self.h)
    }
    pub(crate) fn last_text(&self) -> &[u8] {
        &self.last_str[..self.last_len as usize]
    }
    pub(crate) fn repeated(&self) -> bool {
        self.repeat
    }
    pub(crate) fn short(&self) -> bool {
        self.h.short_
    }
    pub(crate) fn ends(&self) -> bool {
        self.ends
    }
    /// The leaf the rows are grouped by, or -1.
    pub(crate) fn grouped(&self) -> c_int {
        self.grouped
    }
    pub(crate) fn compact(&self) -> bool {
        self.cur[..self.ncur].iter().any(|c| self.h.source(c.src).compact())
    }
    /// Whether the entry given last is visible and exact, by what its source knows.
    pub(crate) fn state(&mut self, tid: &CItemPointerData) -> Result<c_int, SiftError> {
        let Some(at) = self.prev else { return Ok(SIFT_GORD_UNKNOWN) };
        let c = &mut self.cur[at];
        if c.clean == 0 {
            // SAFETY: the source is open.
            let clean = unsafe { sift_rs_col_gorder_clean(self.h.src_mut(), c.src)? };
            c.clean = if clean { 1 } else { 2 };
        }
        if c.clean == 1 {
            return Ok(SIFT_GORD_EXACT);
        }
        self.h.exact(c.src, tid_to_key_d(tid))
    }
    /// Reads the values of `leaf` of the rows into `val`, and how each is held into `st`.
    pub(crate) fn values(
        &self,
        leaf: c_int,
        seg: &[c_int],
        tid: &[u64],
        val: &mut [i64],
        st: &mut [u8],
    ) -> Result<(), SiftError> {
        let n = seg.len().min(tid.len());
        let mut src = self.h.src;
        // SAFETY: the merge is the only user of the source while one of its methods runs.
        unsafe { sift_rs_col_gorder_values(src.as_mut(), leaf, &seg[..n], &tid[..n], val, st) }
    }
}
mod skip;
mod step;
