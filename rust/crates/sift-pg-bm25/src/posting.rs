use crate::consts::{SIFT_TERM_ALL_TF1, SIFT_TERM_FMT11, SIFT_TERM_SPARSE};
use crate::{SIFT_GROUPED, SIFT_LIST, SIFT_LIST_OB_MAX, SiftTermInfo};
use core::ffi::CStr;
use core::ptr::NonNull;
use sift_abi::bytes::u32_at;
use sift_abi::varint::get_varint_upto;
use sift_bm25::SIFT_BLKS_PER_SB;
use sift_bm25::bitmap::{check_blob_cstr, grouped_table_bytes};
use sift_bm25::posting::postw_logic::{CGroupScore, CTfCkpt, CWinDirEnt};
use sift_bm25::posting::tf::{post_check_mem, post_count_blkbound_rows, post_fmt11_bytes, stream_finish_layout};
use sift_bm25::posting::{SIFT_POST_WINDOW, SiftBmw128, list_restart_count};
use sift_bm25::varint::align4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PostingSlice<T> {
    data: Option<NonNull<T>>,
    len: usize,
}
impl<T> PostingSlice<T> {
    pub(super) fn bound(&self) -> bool {
        self.data.is_some()
    }
    /// The backing storage remains pinned until the cursor is rebound or destroyed.
    pub(super) unsafe fn bind(values: &[T]) -> Self {
        Self { data: Some(NonNull::from(values).cast()), len: values.len() }
    }
}
impl<T> core::ops::Deref for PostingSlice<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.data.map_or(&[], |p| unsafe { crate::guard::opt_slice(p.as_ptr(), self.len) })
    }
}

#[derive(Debug, Default)]
pub struct Resident {
    pub(super) blob: PostingSlice<u8>,
    pub(super) scores: PostingSlice<CGroupScore>,
    pub(super) rows: PostingSlice<u8>,
    windows: PostingSlice<CWinDirEnt>,
    pub(super) checkpoints: PostingSlice<CTfCkpt>,
    pub(super) restarts: PostingSlice<[u8; 24]>,
    pub(super) bmw: PostingSlice<SiftBmw128>,
    l1: usize,
    nib: usize,
    esc: usize,
}

#[derive(Debug)]
pub enum Damage {
    Dictionary,
    Malformed(&'static CStr),
    Codec(&'static CStr),
}
use Damage::Dictionary;

unsafe impl crate::record::Record for u8 {}
unsafe impl crate::record::Record for [u8; 24] {}
unsafe impl crate::record::Record for CGroupScore {}
unsafe impl crate::record::Record for CWinDirEnt {}
unsafe impl crate::record::Record for CTfCkpt {}
unsafe impl crate::record::Record for SiftBmw128 {}

impl<T: crate::record::Record> PostingSlice<T> {
    // The cursor pins the blob and its clones share the same immutable records.
    unsafe fn take(bytes: &mut &[u8], n: usize) -> Result<Self, Damage> {
        let (head, tail) = bytes.split_at_checked(n * size_of::<T>()).ok_or(Dictionary)?;
        let (before, records, after) = unsafe { head.align_to::<T>() };
        if !before.is_empty() || !after.is_empty() {
            return Err(Dictionary);
        }
        *bytes = tail;
        Ok(unsafe { Self::bind(records) })
    }
}

impl Resident {
    pub(super) fn fmt11_bytes(&self, flags: u8) -> u64 {
        post_fmt11_bytes(flags, self.restarts.len() as u32, self.windows.len() as u32, self.checkpoints.len() as u32)
    }

    pub(super) fn l1(&self) -> &[u8] {
        &self.blob[self.l1..self.nib]
    }
    pub(super) fn nibbles(&self) -> &[u8] {
        &self.blob[self.nib..self.esc]
    }
    pub(super) fn escapes(&self) -> &[u8] {
        &self.blob[self.esc..]
    }

    pub fn check(&self, info: &SiftTermInfo) -> bool {
        post_check_mem(
            info.df,
            info.flags,
            info.nnib,
            info.codec_len,
            &info.inline_keys,
            &info.inline_tf,
            (!self.blob.is_empty()).then_some(&self.blob),
            self.scores.len() as u32,
            (!self.scores.is_empty()).then_some(&self.scores),
            &self.rows,
            &self.checkpoints,
            &self.windows,
            &self.restarts,
            self.blob.data.map(|_| self.l1),
            self.blob.data.map(|_| self.nib),
            self.blob.data.map(|_| self.esc),
        )
    }

    /// # Safety
    /// The blob stays immutable and pinned for the lifetime of this cursor and its clones.
    pub unsafe fn attach(info: &SiftTermInfo, blob: &[u8], verify: bool) -> Result<(Self, u32), Damage> {
        let codec = blob.get(..info.codec_len as usize).ok_or(Dictionary)?;
        let sparse = info.flags & SIFT_TERM_SPARSE != 0;
        let kind = if sparse { SIFT_LIST } else { SIFT_GROUPED };
        if codec.len() < 4 || i32::from(codec[0] & 15) != kind {
            return Err(Dictionary);
        }
        let ng = if sparse {
            let (df, _) = get_varint_upto(&codec[2..], 56).ok_or(Damage::Codec(c"varint longer than 56 bits"))?;
            if df != u64::from(info.df) || u32::from(codec[1]) > SIFT_LIST_OB_MAX {
                return Err(Dictionary);
            }
            0
        } else {
            if codec.len() < grouped_table_bytes(0, false) || u32_at(codec, 4) != info.df {
                return Err(Dictionary);
            }
            let ng = u32_at(codec, 8);
            if grouped_table_bytes(ng, false) > codec.len() {
                return Err(Dictionary);
            }
            ng as usize
        };
        if verify && let Some(detail) = check_blob_cstr(codec) {
            return Err(Damage::Malformed(detail));
        }
        let mut data = Self { blob: unsafe { PostingSlice::bind(blob) }, ..Self::default() };
        let fmt11 = info.flags & SIFT_TERM_FMT11 != 0;
        let count = if fmt11 { list_restart_count(info.df) } else { 0 };
        let mut rest = if blob.len() == codec.len() {
            if !sparse || info.flags & SIFT_TERM_ALL_TF1 == 0 || count != 0 {
                return Err(Dictionary);
            }
            &blob[blob.len()..]
        } else {
            blob.get(align4(info.codec_len) as usize..).ok_or(Dictionary)?
        };
        unsafe {
            if sparse {
                data.restarts = PostingSlice::take(&mut rest, count)?;
            } else {
                let (rows, checkpoints) = if fmt11 {
                    let (header, tail) = rest.split_at_checked(8).ok_or(Dictionary)?;
                    rest = tail;
                    data.windows = PostingSlice::take(&mut rest, ng.div_ceil(SIFT_POST_WINDOW))?;
                    (u32_at(header, 0) as usize, u32_at(header, 4) as usize)
                } else {
                    (0, 0)
                };
                data.scores = PostingSlice::take(&mut rest, ng)?;
                let nrows = post_count_blkbound_rows(&data.scores) as usize;
                if fmt11 && (rows != nrows || checkpoints > ng) {
                    return Err(Dictionary);
                }
                data.rows = PostingSlice::take(&mut rest, nrows * SIFT_BLKS_PER_SB)?;
                data.checkpoints = PostingSlice::take(&mut rest, checkpoints)?;
            }
            let start = (blob.len() - rest.len()) as u64;
            let (_, nbmw, l1, nib, esc, _, nck) =
                stream_finish_layout(info.flags, info.df, info.nnib, info.pos_len, start, blob.len() as u64)
                    .ok_or(Dictionary)?;
            data.bmw = PostingSlice::take(&mut rest, nbmw as usize)?;
            data.l1 = l1 as usize;
            if info.flags & SIFT_TERM_ALL_TF1 == 0 {
                if info.nnib == 0 {
                    return Err(Dictionary);
                }
                data.nib = nib as usize;
                data.esc = esc as usize;
            } else {
                data.nib = data.l1;
                data.esc = data.l1;
            }
            Ok((data, nck))
        }
    }
}
