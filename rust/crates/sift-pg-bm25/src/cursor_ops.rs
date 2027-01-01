use super::cursor::{cur_ended, cur_found};
use super::cursor_list::{sift_rs_or_heap_build, sift_rs_or_merge_at, sift_rs_or_sift_down};
use super::{SIFT_GRP_BYTES, SiftCur, active_kernels};
use crate::dispatch::host_try;
use crate::seg_abi::GroupPages;
use core::ffi::CStr;
use core::ptr;

use crate::bitmap_api::{and_seek, andnot_seek, gr_seek, ls_seek, or_seek};
use sift_bm25::bitmap::combinator::{
    CurHost, CurKind, and_seek_lim, andnot_seek_lim, cur_count, cur_est, cur_tids, or_seek_lim, peek_gid_lim, seek_eq,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25::simd::SiftGrp;
pub(super) fn damage(msg: &'static CStr) -> SiftError {
    SiftError::corrupt_data(msg.to_string_lossy().into_owned())
}
use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
#[repr(C)]
#[derive(Debug)]
pub(super) struct CursorScratch<'p> {
    data: Option<ptr::NonNull<MaybeUninit<u8>>>,
    len: usize,
    pin: PhantomData<&'p mut [MaybeUninit<u8>]>,
}
pub(super) enum Combine {
    And(GroupPages),
    Or,
    AndNot,
}
impl<'p> CursorScratch<'p> {
    pub(super) fn new(bytes: &'p mut [MaybeUninit<u8>]) -> Self {
        let len = bytes.len();
        Self { data: Some(ptr::NonNull::from(bytes).cast()), len, pin: PhantomData }
    }
    pub(super) fn bytes(&mut self) -> &mut [MaybeUninit<u8>] {
        // SAFETY: `new` took the only borrow of these bytes for `'p`.
        self.data.map_or(&mut [], |p| unsafe { opt_slice_mut(p.as_ptr(), self.len) })
    }
    // In-place intersection still reads the old group, so keep the kernel output a raw write.
    pub(super) unsafe fn combine(&mut self, index: usize, a: &SiftGrp, b: &SiftGrp, out: &mut SiftGrp, op: Combine) {
        let at = (index & 1) * SIFT_GRP_BYTES;
        let data = self.data.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
        assert!(!data.is_null() && at + SIFT_GRP_BYTES <= self.len);
        let kernels = active_kernels();
        unsafe {
            let dst = data.add(at).cast();
            match op {
                Combine::And(mask) => (kernels.and2)(a, b, mask.as_ptr(), out, dst),
                Combine::Or => (kernels.or2)(a, b, out, dst),
                Combine::AndNot => (kernels.andnot)(a, b, out, dst),
            }
        }
    }
    /// Only PostgreSQL-allocated scratch has a chunk header.
    pub(super) unsafe fn allocation_bytes(&self) -> usize {
        self.data.map_or(0, |p| unsafe { crate::dispatch::pg_mem_chunk_space(p.as_ref()) })
    }
}
/// A cursor of the tree that pins `'p`, reached for `'r`.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(super) struct CurRef<'r, 'p>(pub(super) &'r Cell<SiftCur<'p>>);
pub(super) type PostingCursorRef<'p> = CurRef<'p, 'p>;
impl<'p> CurRef<'_, 'p> {
    pub(super) unsafe fn read(&self) -> &SiftCur<'p> {
        unsafe { &*self.0.as_ptr() }
    }
    pub(super) unsafe fn write(&mut self) -> &mut SiftCur<'p> {
        unsafe { &mut *self.0.as_ptr() }
    }
}
#[repr(transparent)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CursorLink<'p>(Option<ptr::NonNull<Cell<SiftCur<'p>>>>);
impl<'p> CursorLink<'p> {
    /// The segment owns the cursor for the lifetime of the operator or ranking pass.
    pub(super) unsafe fn bind(cursor: Option<&mut SiftCur<'p>>) -> Self {
        Self(cursor.map(|c| ptr::NonNull::from(Cell::from_mut(c))))
    }
    pub(super) fn get(&self) -> Option<PostingCursorRef<'p>> {
        self.0.map(|p| CurRef(unsafe { p.as_ref() }))
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CursorSlots<'p> {
    storage: Option<ptr::NonNull<core::mem::MaybeUninit<CursorLink<'p>>>>,
    capacity: usize,
    len: usize,
}
impl<'p> CursorSlots<'p> {
    /// The operator owns the slots and all child cursors stay live through its final seek.
    pub(super) unsafe fn bind(slots: &mut [core::mem::MaybeUninit<CursorLink<'p>>]) -> Self {
        Self { storage: Some(ptr::NonNull::from(&mut *slots).cast()), capacity: slots.len(), len: 0 }
    }
    pub(super) unsafe fn initialized(kids: &mut [PostingCursorRef<'p>]) -> Self {
        Self { storage: Some(ptr::NonNull::from(&mut *kids).cast()), capacity: kids.len(), len: kids.len() }
    }
    pub(super) fn clear(&mut self) {
        self.len = 0;
    }
    pub(super) unsafe fn push(&mut self, kid: &'p Cell<SiftCur<'p>>) {
        let storage = self.storage.map_or(&mut [][..], |p| unsafe { opt_slice_mut(p.as_ptr(), self.capacity) });
        storage[self.len].write(CursorLink(Some(ptr::NonNull::from(kid))));
        self.len += 1;
    }
    pub(super) fn entries(&self) -> &[PostingCursorRef<'p>] {
        self.storage.map_or(&[], |p| unsafe { opt_slice(p.as_ptr().cast(), self.len) })
    }
    pub(super) fn entries_mut(&mut self) -> &mut [PostingCursorRef<'p>] {
        self.storage.map_or(&mut [], |p| unsafe { opt_slice_mut(p.as_ptr().cast(), self.len) })
    }
}
#[derive(Default)]
struct FfiCurHost<'r, 'p> {
    tree: PhantomData<CurRef<'r, 'p>>,
}
impl<'p> SiftCur<'p> {
    pub(super) fn reset(&mut self) {
        self.state = 0;
        self.g = SiftGrp::default();
        self.cur_kind = 0;
        self.tf = Default::default();
        self.ub = Default::default();
        self.stream = Default::default();
        self.ub1 = 255;
    }
    pub(super) unsafe fn children(&self) -> &[PostingCursorRef<'p>] {
        unsafe { self.u.op.kids.entries() }
    }

    pub(super) fn kind(&self) -> CurKind {
        let Some(seek) = self.seek else { return CurKind::Other };
        let matches = |f: unsafe extern "C" fn(_, _) -> _| ptr::fn_addr_eq(seek, f);
        if matches(gr_seek) {
            CurKind::Grouped
        } else if matches(ls_seek) {
            CurKind::List
        } else if matches(and_seek) {
            CurKind::And
        } else if matches(or_seek) {
            CurKind::Or
        } else if matches(andnot_seek) {
            CurKind::AndNot
        } else {
            CurKind::Other
        }
    }
}
impl SiftCur<'_> {
    unsafe fn locate_gr(&mut self, target: u32) -> Result<Option<(u32, super::GroupEntry)>, SiftError> {
        unsafe {
            let gr = &self.u.gr;
            let start = if self.state == 0 { 0 } else { gr.i + 1 };
            if let Some(stream) = self.stream.get_mut() {
                stream.locate(start, target)
            } else {
                Ok(gr.locate(start, target))
            }
        }
    }
}
impl<'r, 'p: 'r> CurHost for FfiCurHost<'r, 'p> {
    type Id = CurRef<'r, 'p>;
    type Err = SiftError;
    fn kind(&self, id: Self::Id) -> CurKind {
        unsafe { id.read().kind() }
    }
    fn state(&self, id: Self::Id) -> i32 {
        unsafe { id.read().state }
    }
    fn set_state(&mut self, mut id: Self::Id, st: i32) {
        unsafe { id.write().state = st };
    }
    fn cur_gid(&self, id: Self::Id) -> u32 {
        unsafe { id.read().g.gid }
    }
    fn cur_pages(&self, id: Self::Id) -> GroupPages {
        unsafe { id.read().g.pages }
    }
    fn kids_len(&self, id: Self::Id) -> usize {
        unsafe { id.read().u.op.kids.len }
    }
    fn kid(&self, id: Self::Id, idx: usize) -> Self::Id {
        unsafe { CurRef((&*id.0.as_ptr()).children()[idx].0) }
    }
    fn gr_locate_and_decode(&mut self, mut id: Self::Id, target: u32) -> Result<bool, SiftError> {
        unsafe {
            let c = id.write();
            if c.state == 2 {
                return Ok(false);
            }
            if c.state == 1 && c.g.gid >= target {
                return Ok(true);
            }
            let Some((i, entry)) = c.locate_gr(target)? else {
                return Ok(cur_ended(c));
            };
            let gr = &mut c.u.gr;
            gr.i = i;
            gr.current = entry;
            let len = entry.length(gr)?;
            let payload = if let Some(stream) = c.stream.get_mut() {
                let (st, mut host) = stream.parts();
                st.read_group_payload(&mut host, entry.lo, len)?
            } else {
                &gr.payload()[entry.lo as usize..entry.hi as usize]
            };
            let dst = c.buf.bytes();
            let group = entry.decode(payload, dst)?;
            Ok(cur_found(c, group))
        }
    }
    fn gr_peek_gid(&mut self, mut id: Self::Id, target: u32) -> Result<u32, SiftError> {
        unsafe {
            let c = id.write();
            if c.state == 2 {
                return Ok(u32::MAX);
            }
            if c.state == 1 && c.g.gid >= target {
                c.u.gr.peek = c.u.gr.current;
                return Ok(c.g.gid);
            }
            let Some((_, entry)) = c.locate_gr(target)? else {
                cur_ended(c);
                return Ok(u32::MAX);
            };
            c.u.gr.peek = entry;
            Ok(entry.key >> 8)
        }
    }
    fn gr_peek_pages(&mut self, id: Self::Id) -> Result<Option<GroupPages>, SiftError> {
        unsafe { peek_pages(id.read()) }
    }
    fn leaf_seek(&mut self, id: Self::Id, target: u32) -> Result<bool, SiftError> {
        let c = id.0.as_ptr();
        if self.kind(id) == CurKind::List {
            return unsafe { (&mut *c).seek_list(target) };
        }
        unsafe {
            let Some(seek) = (*c).seek else { return Ok(false) };
            host_try(|| seek(c, target)).map(|g| !g.is_null())
        }
    }
    fn or_has_heap(&self, id: Self::Id) -> bool {
        unsafe { id.read().u.op.heap.storage.is_some() }
    }
    fn or_heapified(&self, id: Self::Id) -> bool {
        unsafe { id.read().u.op.heapified != 0 }
    }
    fn set_or_heapified(&mut self, mut id: Self::Id, v: bool) {
        unsafe { id.write().u.op.heapified = u8::from(v) };
    }
    fn or_hlen(&self, id: Self::Id) -> usize {
        unsafe { id.read().u.op.hlen.max(0) as usize }
    }
    fn set_or_hlen(&mut self, mut id: Self::Id, n: usize) {
        unsafe { id.write().u.op.hlen = n as i32 };
    }
    fn or_heap_build(&mut self, mut id: Self::Id) -> usize {
        unsafe { sift_rs_or_heap_build(&mut id.write().u.op) }
    }
    fn or_heap_top(&self, id: Self::Id) -> Self::Id {
        unsafe { CurRef((&*id.0.as_ptr()).u.op.heap.entries()[0].0) }
    }
    fn or_heap_sift_down(&mut self, mut id: Self::Id, hlen: usize, i: usize) {
        unsafe { sift_rs_or_sift_down(&mut id.write().u.op.heap.entries_mut()[..hlen], i) };
    }
    fn or_heap_park_top(&mut self, mut id: Self::Id, new_hlen: usize) {
        unsafe { id.write().u.op.heap.entries_mut().swap(0, new_hlen) };
    }
    fn or_merge_at(&mut self, id: Self::Id, mg: u32, hlen: usize) {
        unsafe { sift_rs_or_merge_at(&mut *id.0.as_ptr(), mg, hlen as i32) };
    }
    fn and2_into(&mut self, mut dst: Self::Id, a: Self::Id, b: Self::Id, mask: GroupPages) {
        unsafe {
            let dc = dst.write();
            let ac = a.read();
            let bc = b.read();
            dc.buf.combine(0, &ac.g, &bc.g, &mut dc.g, Combine::And(mask))
        };
    }
    fn and2_self(&mut self, mut dst: Self::Id, b: Self::Id) {
        unsafe {
            let dc = dst.write();
            let bc = b.read();
            let m = dc.g.pages;
            let g_copy = dc.g;
            dc.buf.combine(0, &g_copy, &bc.g, &mut dc.g, Combine::And(m));
        }
    }
    fn or2_into(&mut self, mut dst: Self::Id, acc_is_dst: bool, acc_id: Self::Id, b: Self::Id, buf_slot: usize) {
        unsafe {
            let dc = dst.write();
            let bc = b.read();
            let a = if acc_is_dst { dc.g } else { acc_id.read().g };
            dc.buf.combine(buf_slot, &a, &bc.g, &mut dc.g, Combine::Or);
        }
    }
    fn andnot_into(&mut self, mut dst: Self::Id, a: Self::Id, b: Self::Id) {
        unsafe {
            let dc = dst.write();
            let ac = a.read();
            let bc = b.read();
            dc.buf.combine(0, &ac.g, &bc.g, &mut dc.g, Combine::AndNot)
        };
    }
    fn copy_grp(&mut self, mut dst: Self::Id, src: Self::Id) {
        unsafe { dst.write().g = src.read().g };
    }
    fn and_count2(&self, a: Self::Id, b: Self::Id) -> u64 {
        unsafe { (active_kernels().and_count)(&a.read().g, &b.read().g) }
    }
    fn grp_count(&self, id: Self::Id) -> u64 {
        unsafe {
            let g = &id.read().g;
            if g.n != 0 {
                u64::from(g.n)
            } else {
                let np = (active_kernels().popcount)(g.pages.as_ptr().cast::<u8>(), 32);
                (active_kernels().popcount)(g.off, (np as usize) * (g.w as usize))
            }
        }
    }
    fn cur_total(&self, id: Self::Id) -> Option<u64> {
        if unsafe { id.read().state } != 0 {
            return None;
        }
        match self.kind(id) {
            CurKind::Grouped => Some(self.gr_total(id)),
            CurKind::List => Some(self.ls_total(id)),
            _ => None,
        }
    }
    fn gr_total(&self, id: Self::Id) -> u64 {
        unsafe { u64::from(id.read().u.gr.total) }
    }
    fn ls_total(&self, id: Self::Id) -> u64 {
        unsafe {
            let c = id.read();
            u64::from(c.stream.get().map_or_else(|| c.u.ls.n, |s| s.state.df))
        }
    }
    fn op_est(&self, id: Self::Id) -> u64 {
        unsafe { id.read().u.op.est }
    }
}
pub(super) enum Op {
    And,
    Or,
    AndNot,
}

pub(super) unsafe fn init_op<'p>(c: &mut SiftCur<'p>, kids: &mut [PostingCursorRef<'p>], op: Op) {
    c.reset();
    let host = FfiCurHost::default();
    let estimate = |kid: &PostingCursorRef<'p>| cur_est(&host, *kid);
    let est = match op {
        Op::And => {
            c.seek = Some(and_seek);
            c.cur_kind = 2;
            kids.sort_by_cached_key(estimate);
            kids.first().map_or(u64::MAX, estimate)
        }
        Op::Or => {
            c.seek = Some(or_seek);
            kids.iter().map(estimate).fold(0, u64::wrapping_add)
        }
        Op::AndNot => {
            c.seek = Some(andnot_seek);
            estimate(&kids[0])
        }
    };
    c.u.op = super::SiftCurOp {
        kids: unsafe { CursorSlots::initialized(kids) },
        heap: Default::default(),
        hlen: 0,
        heapified: 0,
        est,
    };
}

pub(super) unsafe fn seek_group<'c>(
    c: &'c mut SiftCur<'_>,
    target: u32,
    kind: CurKind,
) -> Result<Option<&'c SiftGrp>, SiftError> {
    let c = Cell::from_mut(c);
    let id = CurRef(&*c);
    let h = &mut FfiCurHost::default();
    let found = match kind {
        CurKind::Grouped => h.gr_locate_and_decode(id, target)?,
        CurKind::List => h.leaf_seek(id, target)?,
        CurKind::And => and_seek_lim(h, id, target, u32::MAX)?,
        CurKind::Or => or_seek_lim(h, id, target, u32::MAX)?,
        CurKind::AndNot => andnot_seek_lim(h, id, target, u32::MAX)?,
        CurKind::Other => seek_eq(h, id, target)?,
    };
    // SAFETY: the seek is over, so nothing else writes the cursor while `'c` lasts.
    Ok(found.then_some(unsafe { &(*c.as_ptr()).g }))
}
pub(super) unsafe fn peek_gid(c: &mut SiftCur<'_>, target: u32) -> Result<u32, SiftError> {
    peek_gid_lim(&mut FfiCurHost::default(), CurRef(Cell::from_mut(c)), target, u32::MAX)
}
pub(super) unsafe fn peek_pages(c: &SiftCur<'_>) -> Result<Option<GroupPages>, SiftError> {
    if c.kind() != CurKind::Grouped {
        return Ok(None);
    }
    unsafe {
        let Some(off) = c.u.gr.peek_offset() else { return Ok(None) };
        if let Some(stream) = c.stream.get() {
            return stream.peek(off).map(Some);
        }
        let payload = c.u.gr.payload();
        Ok(Some(core::array::from_fn(|i| sift_abi::bytes::u64_at(payload, off as usize + i * 8))))
    }
}
pub(super) unsafe fn count(c: &mut SiftCur<'_>) -> Result<u64, SiftError> {
    cur_count(&mut FfiCurHost::default(), CurRef(Cell::from_mut(c)))
}
pub(super) unsafe fn tids(
    c: &mut SiftCur<'_>,
    mut append: impl FnMut(&SiftGrp, usize) -> usize,
) -> Result<usize, SiftError> {
    cur_tids(&mut FfiCurHost::default(), CurRef(Cell::from_mut(c)), |_, id, at| unsafe { append(&id.read().g, at) })
}
