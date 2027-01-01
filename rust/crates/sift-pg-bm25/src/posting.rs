use crate::consts::{SIFT_TERM_ALL_TF1, SIFT_TERM_FMT11, SIFT_TERM_SPARSE};
use crate::{SIFT_GROUPED, SIFT_LIST, SIFT_LIST_OB_MAX, SiftTermInfo};
use core::ffi::CStr;
use core::marker::PhantomData;
use core::mem::size_of;
use core::ptr::NonNull;
use sift_abi::bytes::u32_at;
use sift_abi::varint::get_varint_upto;
use sift_bm25::SIFT_BLKS_PER_SB;
use sift_bm25::bitmap::{check_blob_cstr, grouped_table_bytes};
use sift_bm25::posting::postw_logic::{CGroupScore, CTfCkpt, CWinDirEnt};
use sift_bm25::posting::stream_tf::decode_tf_ckpt;
use sift_bm25::posting::tf::{post_check_mem, post_count_blkbound_rows, post_fmt11_bytes, stream_finish_layout};
use sift_bm25::posting::{SIFT_POST_WINDOW, SiftBmw128, list_restart_count};
use sift_bm25::varint::align4;

/// A slice of pinned bytes in the layout of `{ ptr, len }` that C declares for a cursor.
#[repr(C)]
#[derive(Debug)]
pub(super) struct PostingSlice<'p, T> {
    data: Option<NonNull<T>>,
    len: usize,
    pin: PhantomData<&'p [T]>,
}
impl<T> Clone for PostingSlice<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for PostingSlice<'_, T> {}
impl<T> Default for PostingSlice<'_, T> {
    fn default() -> Self {
        Self { data: None, len: 0, pin: PhantomData }
    }
}
impl<'p, T> PostingSlice<'p, T> {
    pub(super) fn bound(&self) -> bool {
        self.data.is_some()
    }
    pub(super) fn new(values: &'p [T]) -> Self {
        Self { data: Some(NonNull::from(values).cast()), len: values.len(), pin: PhantomData }
    }
    pub(super) fn get(self) -> &'p [T] {
        // SAFETY: `new` took these parts from a slice that lives for `'p`.
        self.data.map_or(&[], |p| unsafe { crate::guard::opt_slice(p.as_ptr(), self.len) })
    }
}
impl<T> core::ops::Deref for PostingSlice<'_, T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.get()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Resident<'p> {
    pub(super) blob: PostingSlice<'p, u8>,
    pub(super) scores: PostingSlice<'p, u8>,
    pub(super) rows: PostingSlice<'p, u8>,
    windows: PostingSlice<'p, u8>,
    pub(super) checkpoints: PostingSlice<'p, u8>,
    pub(super) restarts: PostingSlice<'p, [u8; 24]>,
    pub(super) bmw: PostingSlice<'p, u8>,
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

fn take<'p>(bytes: &mut &'p [u8], n: usize) -> Result<PostingSlice<'p, u8>, Damage> {
    let (head, tail) = bytes.split_at_checked(n).ok_or(Dictionary)?;
    *bytes = tail;
    Ok(PostingSlice::new(head))
}
fn take_restarts<'p>(bytes: &mut &'p [u8], n: usize) -> Result<PostingSlice<'p, [u8; 24]>, Damage> {
    Ok(PostingSlice::new(take(bytes, n * 24)?.get().as_chunks::<24>().0))
}

fn decode_score(raw: &[u8]) -> CGroupScore {
    CGroupScore {
        nib_base: u32_at(raw, 0),
        esc_base: u32_at(raw, 4),
        bound: raw[8],
        flags: raw[9],
        blk_mask: u16::from_le_bytes([raw[10], raw[11]]),
    }
}
fn decode_window(raw: &[u8]) -> CWinDirEnt {
    CWinDirEnt { last_gid: [raw[0], raw[1], raw[2]], max_bound: raw[3], row_prefix: u32_at(raw, 4) }
}
impl<'p> Resident<'p> {
    pub(super) fn fmt11_bytes(&self, flags: u8) -> u64 {
        post_fmt11_bytes(
            flags,
            self.restarts.len() as u32,
            (self.windows.len() / 8) as u32,
            (self.checkpoints.len() / 24) as u32,
        )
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

    pub(super) fn score_count(&self) -> usize {
        self.scores.len() / 12
    }
    pub(super) fn score(&self, i: usize) -> CGroupScore {
        decode_score(&self.scores[i * 12..][..12])
    }
    pub(super) fn scores_decoded(&self) -> Vec<CGroupScore> {
        (0..self.score_count()).map(|i| self.score(i)).collect()
    }
    pub(super) fn checkpoints_decoded(&self) -> Vec<CTfCkpt> {
        self.checkpoints.chunks_exact(24).map(decode_tf_ckpt).collect()
    }
    fn windows_decoded(&self) -> Vec<CWinDirEnt> {
        self.windows.chunks_exact(8).map(decode_window).collect()
    }

    pub fn check(&self, info: &SiftTermInfo) -> bool {
        let scores = self.scores_decoded();
        let checkpoints = self.checkpoints_decoded();
        let windows = self.windows_decoded();
        post_check_mem(
            info.df,
            info.flags,
            info.nnib,
            info.codec_len,
            &info.inline_keys,
            &info.inline_tf,
            (!self.blob.is_empty()).then_some(&self.blob),
            scores.len() as u32,
            (!scores.is_empty()).then_some(&scores),
            &self.rows,
            &checkpoints,
            &windows,
            &self.restarts,
            self.blob.data.map(|_| self.l1),
            self.blob.data.map(|_| self.nib),
            self.blob.data.map(|_| self.esc),
        )
    }

    pub fn attach(info: &SiftTermInfo, blob: &'p [u8], verify: bool) -> Result<(Self, u32), Damage> {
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
        let mut data = Self { blob: PostingSlice::new(blob), ..Self::default() };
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
        if sparse {
            data.restarts = take_restarts(&mut rest, count)?;
        } else {
            let (rows, checkpoints) = if fmt11 {
                let (header, tail) = rest.split_at_checked(8).ok_or(Dictionary)?;
                rest = tail;
                data.windows = take(&mut rest, ng.div_ceil(SIFT_POST_WINDOW) * 8)?;
                (u32_at(header, 0) as usize, u32_at(header, 4) as usize)
            } else {
                (0, 0)
            };
            data.scores = take(&mut rest, ng * 12)?;
            let nrows = post_count_blkbound_rows(&data.scores_decoded()) as usize;
            if fmt11 && (rows != nrows || checkpoints > ng) {
                return Err(Dictionary);
            }
            data.rows = take(&mut rest, nrows * SIFT_BLKS_PER_SB)?;
            data.checkpoints = take(&mut rest, checkpoints * 24)?;
        }
        let start = (blob.len() - rest.len()) as u64;
        let (_, nbmw, l1, nib, esc, _, nck) =
            stream_finish_layout(info.flags, info.df, info.nnib, info.pos_len, start, blob.len() as u64)
                .ok_or(Dictionary)?;
        data.bmw = take(&mut rest, nbmw as usize * size_of::<SiftBmw128>())?;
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

    pub fn block_bounds(&self) -> Vec<SiftBmw128> {
        self.bmw
            .chunks_exact(size_of::<SiftBmw128>())
            .map(|b| SiftBmw128::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect()
    }
}
