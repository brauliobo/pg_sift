use super::{GroupEntry, SiftCur};
use crate::cursor_list::sift_rs_ls_seek;
use crate::cursor_ops::damage;
use crate::posting_api::PostCursorHost;
use crate::seg_abi::CSiftStreamReader;
use crate::seg_abi::GroupPages;
use core::cell::Cell;
use core::marker::PhantomData;
use core::ptr::NonNull;
use sift_bm25::posting::stream_driver::{PostStreamHost, PostStreamState};
use sift_bm25::posting::tf::CGroupBounds;
use sift_host::SiftError;

#[derive(Debug)]
pub(super) struct PostingStream {
    pub state: PostStreamState,
    reader: NonNull<Cell<CSiftStreamReader>>,
    bytes: usize,
}

#[repr(transparent)]
#[derive(Default, Debug)]
pub(super) struct StreamSlot<'p>(Option<NonNull<PostingStream>>, PhantomData<&'p mut PostingStream>);

impl<'p> StreamSlot<'p> {
    pub(super) fn attach(&mut self, stream: &'p mut PostingStream) {
        self.0 = Some(NonNull::from(stream));
    }
    pub(super) fn get(&self) -> Option<&PostingStream> {
        // SAFETY: `attach` took the only borrow of the stream for `'p`.
        self.0.map(|p| unsafe { p.as_ref() })
    }
    pub(super) fn get_mut(&mut self) -> Option<&mut PostingStream> {
        // SAFETY: as above, and `&mut self` makes this the only use of that borrow.
        self.0.map(|mut p| unsafe { p.as_mut() })
    }
    pub(super) fn required(&mut self) -> Result<&mut PostingStream, SiftError> {
        self.get_mut().ok_or_else(|| SiftError::invalid("expected a streamed posting cursor"))
    }
}

impl PostingStream {
    pub(super) unsafe fn new(state: PostStreamState, reader: &mut CSiftStreamReader, bytes: usize) -> Self {
        Self { state, reader: NonNull::from(Cell::from_mut(reader)), bytes }
    }
    pub(super) fn host(&self) -> PostCursorHost<'_> {
        unsafe { PostCursorHost::new(self.reader.as_ref(), self.bytes) }
    }
    pub(super) fn parts(&mut self) -> (&mut PostStreamState, PostCursorHost<'_>) {
        unsafe { (&mut self.state, PostCursorHost::new(self.reader.as_ref(), self.bytes)) }
    }
    pub(super) fn bound(&mut self, i: u32) -> Result<&CGroupBounds, SiftError> {
        let (st, mut host) = self.parts();
        let slot = st.ensure_window(&mut host, i)?;
        let w = &st.win[slot];
        Ok(&w.bounds[(i - w.first) as usize])
    }
    pub(super) fn locate(&mut self, start: u32, gid: u32) -> Result<Option<(u32, GroupEntry)>, SiftError> {
        let (st, mut host) = self.parts();
        let idx = st.window_seek_gid(&mut host, start, gid)?;
        if idx >= st.ng {
            return Ok(None);
        }
        let slot = st.ensure_window(&mut host, idx)?;
        let w = &st.win[slot];
        let i = (idx - w.first) as usize;
        let offset = |j: usize| if st.wide { w.poff64[j] } else { u64::from(w.poff32[j]) };
        Ok(Some((
            idx,
            GroupEntry { key: w.key[i], base: w.base[i], next: w.base[i + 1], lo: offset(i), hi: offset(i + 1) },
        )))
    }
    pub(super) fn peek(&self, off: u64) -> Result<GroupPages, SiftError> {
        let mut bytes = [0; 32];
        self.host().read_bytes(self.state.groups + off, &mut bytes)?;
        Ok(core::array::from_fn(|i| sift_abi::bytes::u64_at(&bytes, i * 8)))
    }
    pub(super) unsafe fn seek_list(&mut self, cur: &mut SiftCur<'_>, target: u32) -> Result<bool, SiftError> {
        let (st, mut host) = self.parts();
        let host = &mut host;
        unsafe {
            loop {
                let cur_sp = st.list_span_idx.saturating_sub(1);
                let sp = st.list_seek_target_span(host, target)?;
                if st.list_span_idx == 0 || sp > cur_sp {
                    let slice = st.load_list_spans(host, sp, sp)?;
                    bind_list_span(cur, slice.prev, slice.n);
                }
                if !sift_rs_ls_seek(cur, st.list_span(), target).map_err(damage)? {
                    if st.list_span_hi < st.df {
                        let next_sp = st.list_span_idx;
                        let slice = st.load_list_spans(host, next_sp, next_sp)?;
                        bind_list_span(cur, slice.prev, slice.n);
                        continue;
                    }
                    cur.state = 2;
                    return Ok(false);
                }
                let ls = &cur.u.ls;
                let (at_end, gid) = (ls.i == ls.n, cur.g.gid);
                if at_end
                    && st.list_span_hi < st.df
                    && let Some(slice) = st.list_extend_spans_for_gid(host, gid)?
                {
                    bind_list_span(cur, slice.prev, slice.n);
                    if !sift_rs_ls_seek(cur, st.list_span(), gid).map_err(damage)? {
                        return Err(SiftError::corrupt_index(format!(
                            "sift: term blob at {} does not match its dictionary entry",
                            st.post_off
                        )));
                    }
                }
                cur.g.base += st.list_span_lo;
                return Ok(true);
            }
        }
    }
}
fn bind_list_span(cur: &mut SiftCur<'_>, prev: u64, n: u32) {
    unsafe {
        cur.u.ls.n = n;
        cur.u.ls.position(0, prev, 0);
        cur.state = 0;
    }
}
