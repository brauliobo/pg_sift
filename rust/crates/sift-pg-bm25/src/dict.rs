//! Term dictionary of an open segment.
use crate::SiftTermInfo;
use crate::consts::{SIFT_SEC_DICT, SIFT_SEC_DICTIDX};
use crate::dispatch::stats::pg_dict_stat;
use crate::fst_api::CSiftFstHeader;
use crate::host::{guarded, own_box, pg_alloc_res};
use crate::matcher::TermMatcher;
use crate::seg_abi::{CSiftSegHeaderData, CSiftStreamReader};
use crate::stream::StreamRef;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_bm25::dict::driver::{DictEntryOut, DictIterState, DictReaderState};
use sift_bm25::dict::fst::FstView;
use sift_host::SiftError;

#[derive(Copy, Clone, Debug)]
pub(crate) struct DictFormat {
    pub(crate) fst: bool,
    pub(crate) fmt11: bool,
    pub(crate) slots: bool,
}

#[derive(Debug)]
pub struct SegDict {
    stream: StreamRef,
    mcxt: *mut HostMemCtx,
    state: DictReaderState,
    fst: Option<FstImage>,
}

#[derive(Copy, Clone, Debug)]
struct FstImage {
    data: *const u8,
    len: usize,
    root_off: u64,
}

#[derive(Debug)]
pub struct DictIter(DictIterState);

fn term_info(entry: &DictEntryOut, block: &[u8]) -> SiftTermInfo {
    let inline_pos = entry.inline_pos_abs.and_then(|off| block.get(off..));
    SiftTermInfo {
        df: entry.meta.df,
        ldf: entry.ldf,
        post_off: entry.meta.post_off,
        post_len: entry.meta.post_len,
        codec_len: entry.meta.codec_len,
        nnib: entry.meta.nnib,
        pos_len: entry.meta.pos_len,
        inline_pos: inline_pos.map_or(ptr::null(), <[u8]>::as_ptr),
        inline_keys: entry.meta.inline_keys,
        inline_tf: entry.meta.inline_tf,
        flags: entry.meta.flags,
        max_bound: entry.meta.max_bound,
        slot: entry.slot,
    }
}

fn guarded_visit(
    visit: &mut impl FnMut(&[u8], &SiftTermInfo) -> Result<bool, SiftError>,
    term: &[u8],
    info: &SiftTermInfo,
) -> Result<bool, SiftError> {
    guarded(|| {
        sift_pg_base::ffi_catch_or!(Err(SiftError::invariant("sift: a dictionary visitor panicked")), visit(term, info))
    })
}

impl SegDict {
    /// # Safety
    /// `sr` must be open and live as long as `mcxt`, which owns the returned dictionary.
    pub(crate) unsafe fn open(
        sr: *mut CSiftStreamReader,
        hdr: &CSiftSegHeaderData,
        format: DictFormat,
        mcxt: Option<&HostMemCtx>,
    ) -> Result<*mut Self, SiftError> {
        // SAFETY: the caller keeps `sr` open for the life of the dictionary.
        let mut stream = unsafe { StreamRef::new(sr) }?;
        let (dict, idx, end) = (&hdr.sections[SIFT_SEC_DICT], &hdr.sections[SIFT_SEC_DICTIDX], stream.len());
        let mut state = DictReaderState::open(
            &mut stream,
            dict.off,
            dict.len,
            idx.off,
            idx.len,
            hdr.dictroot_off,
            hdr.dictroot_n,
            hdr.nterms,
            format.fst,
            end,
        )?;
        state.fmt11 = format.fmt11;
        state.slots = format.slots;
        // SAFETY: `mcxt` is a live context.
        unsafe { own_box(mcxt, Self { stream, mcxt: crate::host::context_ptr(mcxt), state, fst: None }) }
    }

    pub(crate) fn lookup(&mut self, term: &[u8]) -> Result<Option<SiftTermInfo>, SiftError> {
        let entry = self.state.lookup(&mut self.stream, term)?;
        Ok(entry.map(|e| term_info(&e, &self.state.blk_buf)))
    }

    pub(crate) fn iter(&mut self, lo: Option<&[u8]>) -> Result<DictIter, SiftError> {
        DictIterState::open(&mut self.state, &mut self.stream, lo).map(DictIter)
    }

    pub(crate) fn scan(
        &mut self,
        lo: Option<&[u8]>,
        hi: Option<&[u8]>,
        visit: impl FnMut(&[u8], &SiftTermInfo) -> Result<bool, SiftError>,
    ) -> Result<(), SiftError> {
        self.scan_skipping(lo, hi, None, visit)
    }

    fn scan_skipping(
        &mut self,
        lo: Option<&[u8]>,
        hi: Option<&[u8]>,
        skip: Option<&TermMatcher>,
        mut visit: impl FnMut(&[u8], &SiftTermInfo) -> Result<bool, SiftError>,
    ) -> Result<(), SiftError> {
        let mut it = self.iter(lo)?;
        while let Some((term, info)) = it.advance(self, hi, skip)? {
            if !guarded_visit(&mut visit, term, &info)? {
                break;
            }
        }
        Ok(())
    }

    /// Visits every term the matcher accepts.
    pub(crate) fn scan_matcher(
        &mut self,
        m: &TermMatcher,
        mut visit: impl FnMut(&[u8], &SiftTermInfo) -> Result<bool, SiftError>,
    ) -> Result<(), SiftError> {
        if self.scan_fst(m, &mut visit)? {
            pg_dict_stat(3, 1);
            return Ok(());
        }
        let (lo, hi) = m.bounds();
        self.scan_skipping(
            Some(lo),
            hi,
            Some(m),
            |term, info| {
                if m.matches(term)? { visit(term, info) } else { Ok(true) }
            },
        )
    }

    fn scan_fst(
        &mut self,
        m: &TermMatcher,
        visit: &mut impl FnMut(&[u8], &SiftTermInfo) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        if self.state.fst_len == 0 || self.state.nblocks == 0 {
            return Ok(false);
        }
        let Some(blocks) = m.fst_blocks(&self.fst_view()?) else {
            return Ok(false);
        };
        let mut buf = Vec::new();
        for block in blocks {
            let more = self.state.visit_block_matching(
                &mut self.stream,
                block,
                &mut buf,
                |term| m.matches(term),
                |term, entry, bytes| guarded_visit(visit, term, &term_info(entry, bytes)),
            )?;
            if !more {
                break;
            }
        }
        Ok(true)
    }

    fn fst_view(&mut self) -> Result<FstView<'_>, SiftError> {
        let fst = match self.fst {
            Some(fst) => fst,
            None => self.load_fst()?,
        };
        self.fst = Some(fst);
        // SAFETY: `load_fst` stored an initialized body that lives in the context owning this dictionary.
        let body = unsafe { sift_pg_base::guard::opt_slice(fst.data, fst.len) };
        Ok(FstView::from_parts(body, fst.root_off))
    }

    fn load_fst(&mut self) -> Result<FstImage, SiftError> {
        let len = self.state.fst_len as usize;
        // SAFETY: `mcxt` owns this dictionary, and the fresh zeroed allocation holds `len` bytes.
        let image = unsafe {
            let data = pg_alloc_res::<u8>(self.mcxt.as_ref(), len.max(1), true, true)?;
            sift_pg_base::guard::opt_slice_mut(data, len)
        };
        self.stream.read(self.state.fst_off, image)?;
        let view = FstView::open_slice(image)?;
        Ok(FstImage { data: image.as_ptr(), len: view.body_len(), root_off: view.root_off() })
    }

    pub(crate) fn samples(
        &mut self,
        max: usize,
        visit: impl FnMut(&[u8], u64, u64) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        self.state.samples(&mut self.stream, max, visit)
    }

    pub(crate) fn fst_bytes(&self) -> u64 {
        match self.state.fst_len {
            0 => 0,
            len => size_of::<CSiftFstHeader>() as u64 + len,
        }
    }
}

impl DictIter {
    pub(crate) fn advance(
        &mut self,
        dict: &mut SegDict,
        hi: Option<&[u8]>,
        skip: Option<&TermMatcher>,
    ) -> Result<Option<(&[u8], SiftTermInfo)>, SiftError> {
        let skip = skip.filter(|m| m.skips()).map(|m| |term: &[u8]| Ok(m.skip(term)));
        let entry = self.0.next_skipping(&mut dict.state, &mut dict.stream, hi, skip)?;
        Ok(entry.map(|e| (&self.0.term_buf[..self.0.term_len], term_info(&e, &self.0.blk_buf))))
    }
}
