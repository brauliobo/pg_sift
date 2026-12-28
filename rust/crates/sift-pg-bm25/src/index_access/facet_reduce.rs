use crate::guard::opt_slice;
use crate::index_access::facet_access::{
    FacetBufTsortOpRsArgs, facet_buf_tsort_op_rs, facet_sort_kb_rs,
};
use crate::index_access::facet_exec::facet_wbuf_scan_rs;
use crate::index_access::host::build::{
    Bm25aFacetReduceOpTryArgs, bm25a_facet_reduce_op_try, bm25a_facet_stat_inc,
};
use crate::index_access::host::system::{bm25a_limit, bm25a_phase_visit, bm25a_work_mem_kb};
use crate::index_access::{check_interrupts, with_mcxt};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::SiftStatus;
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::facet_buf::{facet_buf_decode_rec, facet_buf_encode_rec, facet_buf_sort_kb};
use sift_host::SiftError;
const LIMIT_FACET_SORT_KB: c_int = 10;
const STAT_WBUF_OPENS: c_int = 10;
const STAT_WBUF_DOCS: c_int = 11;
const STAT_WBUF_ORDERED: c_int = 12;
const STAT_WBUF_CONSUMED: c_int = 13;
const STAT_PARTIALS: c_int = 14;
const STAT_EMITTED: c_int = 15;
const STAT_VISITS: c_int = 16;
const STAT_COMPARISONS: c_int = 17;
const STAT_NULLS: c_int = 18;
const STAT_SORT_KB: c_int = 19;
const VISIT_READ_BUFFER: c_int = 9;
const VISIT_BUFFER_COUNT: c_int = 10;
const VISIT_LOAD_PENDING: c_int = 11;
const VISIT_BEGIN_SORT: c_int = 12;
const VISIT_FACET_BEGIN: c_int = 13;
const VISIT_FOLD: c_int = 14;
const VISIT_FACET_FINISH: c_int = 15;
#[derive(Default)]
pub(crate) struct FacetBufferState {
    tsort_handle: *mut c_void,
    pending_rec: Option<Vec<u8>>,
}
impl FacetBufferState {
    pub(crate) fn count(
        &mut self,
        fst: *mut c_void,
        cutoff: u32,
        kb: c_int,
        mut visit: impl FnMut(u64, &[u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        unsafe {
            bm25a_phase_visit(VISIT_BUFFER_COUNT);
            if self.tsort_handle.is_null() {
                if cutoff != u32::MAX {
                    let (mut _ol, mut _ok) = (0, false);
                    let skb = facet_buf_sort_kb(kb);
                    facet_buf_tsort_op_rs(
                        0,
                        skb,
                        ptr::null(),
                        0,
                        &mut self.tsort_handle,
                        ptr::null_mut(),
                        FacetBufTsortOpRsArgs {
                            out_cap: 0,
                            out_len: &mut _ol,
                            ok_out: &mut _ok,
                        },
                    )?;
                }
                struct WbufCtx<'a> {
                    tsort_handle: *mut c_void,
                    cutoff: u32,
                    visit: &'a mut dyn FnMut(u64, &[u8]) -> Result<(), SiftError>,
                    err: Option<SiftError>,
                }
                unsafe extern "C" fn wbuf_doc_cb(
                    ctx: *mut c_void,
                    blk: u32,
                    off: u16,
                    term: *const u8,
                    tlen: c_int,
                ) -> SiftStatus {
                    let wc = unsafe { &mut *(ctx.cast::<WbufCtx<'_>>()) };
                    if wc.err.is_some() {
                        return SiftStatus::ErrInvariant;
                    }
                    if let Err(e) = check_interrupts() {
                        wc.err = Some(e);
                        return SiftStatus::ErrCanceled;
                    }
                    bm25a_facet_stat_inc(STAT_WBUF_DOCS, 1);
                    let tbytes = unsafe { opt_slice(term, tlen.max(0) as usize) };
                    let mut rec = [0u8; 8 + SIFT_MAX_TERM_BYTES];
                    let (key, enc_opt) =
                        facet_buf_encode_rec(blk, off, tbytes, wc.cutoff, &mut rec);
                    if let Some(enc) = enc_opt {
                        bm25a_facet_stat_inc(STAT_WBUF_ORDERED, 1);
                        let (mut _ol, mut _ok) = (0, false);
                        if let Err(e) = unsafe {
                            facet_buf_tsort_op_rs(
                                1,
                                0,
                                rec.as_ptr(),
                                enc as i32,
                                &mut wc.tsort_handle,
                                ptr::null_mut(),
                                FacetBufTsortOpRsArgs {
                                    out_cap: 0,
                                    out_len: &mut _ol,
                                    ok_out: &mut _ok,
                                },
                            )
                        } {
                            wc.err = Some(e);
                            return SiftStatus::ErrInvariant;
                        }
                    } else if let Err(e) = (wc.visit)(key, tbytes) {
                        wc.err = Some(e);
                        return SiftStatus::ErrInvariant;
                    }
                    SiftStatus::Ok
                }
                bm25a_phase_visit(VISIT_READ_BUFFER);
                bm25a_facet_stat_inc(STAT_WBUF_OPENS, 1);
                let mut wctx = WbufCtx {
                    tsort_handle: self.tsort_handle,
                    cutoff,
                    visit: &mut visit,
                    err: None,
                };
                sift_pg_base::host_result!(facet_wbuf_scan_rs(
                    fst,
                    wbuf_doc_cb,
                    (&raw mut wctx).cast::<c_void>()
                ))?;
                if let Some(e) = wctx.err.take() {
                    return Err(e);
                }
                if !self.tsort_handle.is_null() {
                    let (mut _ol, mut _ok) = (0, false);
                    facet_buf_tsort_op_rs(
                        2,
                        0,
                        ptr::null(),
                        0,
                        &mut self.tsort_handle,
                        ptr::null_mut(),
                        FacetBufTsortOpRsArgs {
                            out_cap: 0,
                            out_len: &mut _ol,
                            ok_out: &mut _ok,
                        },
                    )?;
                }
                return Ok(());
            }
            let mut buf = [0u8; 8 + SIFT_MAX_TERM_BYTES];
            loop {
                check_interrupts()?;
                if self.pending_rec.is_none() {
                    let (mut len, mut ok) = (0, false);
                    facet_buf_tsort_op_rs(
                        3,
                        0,
                        ptr::null(),
                        0,
                        &mut self.tsort_handle,
                        buf.as_mut_ptr(),
                        FacetBufTsortOpRsArgs {
                            out_cap: buf.len() as i32,
                            out_len: &mut len,
                            ok_out: &mut ok,
                        },
                    )?;
                    if !ok {
                        break;
                    }
                    bm25a_facet_stat_inc(STAT_WBUF_CONSUMED, 1);
                    self.pending_rec = Some(buf[..(len.max(0) as usize).min(buf.len())].to_vec());
                }
                let Some(rec) = self.pending_rec.as_ref() else {
                    break;
                };
                let Some((key, term_slice)) = facet_buf_decode_rec(rec, cutoff) else {
                    break;
                };
                let term = term_slice.to_vec();
                self.pending_rec = None;
                visit(key, &term)?;
            }
            Ok(())
        }
    }
    pub(crate) fn close(&mut self) {
        if !self.tsort_handle.is_null() {
            let (mut _ol, mut _ok) = (0, false);
            let _ = unsafe {
                facet_buf_tsort_op_rs(
                    4,
                    0,
                    ptr::null(),
                    0,
                    &mut self.tsort_handle,
                    ptr::null_mut(),
                    FacetBufTsortOpRsArgs {
                        out_cap: 0,
                        out_len: &mut _ol,
                        ok_out: &mut _ok,
                    },
                )
            };
            self.tsort_handle = ptr::null_mut();
        }
    }
}
impl Drop for FacetBufferState {
    fn drop(&mut self) {
        self.close();
    }
}
pub(crate) struct FacetReduceState {
    rsinfo: *mut c_void,
    lim: i64,
    kb: c_int,
    partial: bool,
    sort_handle: *mut c_void,
    pending_spool: *mut c_void,
}
struct RedOpArgs<'a1> {
    count: i64,
    slot: &'a1 mut *mut c_void,
    out_buf: *mut u8,
    out_cap: c_int,
}
impl<'a1> RedOpArgs<'a1> {
    #[inline(always)]
    fn new(count: i64, slot: &'a1 mut *mut c_void, out_buf: *mut u8, out_cap: c_int) -> Self {
        Self {
            count,
            slot,
            out_buf,
            out_cap,
        }
    }
}

impl FacetReduceState {
    fn red_op(
        rsinfo: *mut c_void,
        op: c_int,
        partial: bool,
        kb: c_int,
        lim: i64,
        term: Option<&[u8]>,
        RedOpArgs {
            count,
            slot,
            out_buf,
            out_cap,
        }: RedOpArgs<'_>,
    ) -> Result<(c_int, i64, bool), SiftError> {
        let (tp, tl) = match term {
            Some(b) => (b.as_ptr(), b.len() as i32),
            None => (ptr::null(), -1),
        };
        let (ol, oc, ok) =
            sift_pg_base::guard::host_out((0, 0i64, false), |(ol, oc, ok), eb| unsafe {
                bm25a_facet_reduce_op_try(Bm25aFacetReduceOpTryArgs {
                    op,
                    rsinfo,
                    partial,
                    kb,
                    lim,
                    term: tp,
                    term_len: tl,
                    count,
                    state_slot: slot,
                    out_buf,
                    out_cap,
                    out_len: ol,
                    out_count: oc,
                    ok_out: ok,
                    err: eb,
                })
            })?;
        Ok((ol, oc, ok))
    }
    pub(crate) fn begin(
        owner: *mut sift_abi::HostMemCtx,
        rsinfo: *mut c_void,
        lim: i64,
        partial: bool,
        source_kb: c_int,
    ) -> Result<Self, SiftError> {
        bm25a_phase_visit(VISIT_FACET_BEGIN);
        with_mcxt(owner, || {
            let wm = bm25a_work_mem_kb();
            let qtr = wm / 4;
            let lim_kb = bm25a_limit(LIMIT_FACET_SORT_KB, qtr.max(0) as u64) as i32;
            let kb = facet_sort_kb_rs(qtr.min(lim_kb));
            let mut r = Self {
                rsinfo,
                lim,
                kb,
                partial,
                sort_handle: ptr::null_mut(),
                pending_spool: ptr::null_mut(),
            };
            r.begin_sort(partial, source_kb)?;
            Ok(r)
        })
    }
    fn begin_sort(&mut self, partial: bool, other_kb: c_int) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_BEGIN_SORT);
        let wm = bm25a_work_mem_kb();
        if other_kb + self.kb > wm {
            Self::red_op(
                self.rsinfo,
                6,
                false,
                0,
                0,
                None,
                RedOpArgs::new(0, &mut self.pending_spool, ptr::null_mut(), 0),
            )?;
            return Ok(());
        }
        Self::red_op(
            self.rsinfo,
            0,
            partial,
            self.kb,
            self.lim,
            None,
            RedOpArgs::new(0, &mut self.sort_handle, ptr::null_mut(), 0),
        )?;
        if !self.pending_spool.is_null() {
            self.load_pending()?;
        }
        bm25a_facet_stat_inc(STAT_SORT_KB, (self.kb + other_kb).max(0) as u64);
        Ok(())
    }
    fn load_pending(&mut self) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_LOAD_PENDING);
        let mut sp = self.pending_spool;
        self.pending_spool = ptr::null_mut();
        let (_, sp_len, _) = Self::red_op(
            self.rsinfo,
            8,
            false,
            0,
            0,
            None,
            RedOpArgs::new(0, &mut sp, ptr::null_mut(), 0),
        )?;
        let mut buf = [0u8; SIFT_MAX_TERM_BYTES];
        let mut left = sp_len.max(0) as u64;
        while left > 0 {
            check_interrupts()?;
            let (tlen, cnt, _) = Self::red_op(
                self.rsinfo,
                9,
                false,
                0,
                0,
                None,
                RedOpArgs::new(0, &mut sp, buf.as_mut_ptr(), buf.len() as i32),
            )?;
            let tl = tlen.max(0) as usize;
            self.put_into_sort(Some(&buf[..tl]), cnt)?;
            left = left.saturating_sub((8 + 4 + tl) as u64);
        }
        Self::red_op(
            self.rsinfo,
            10,
            false,
            0,
            0,
            None,
            RedOpArgs::new(0, &mut sp, ptr::null_mut(), 0),
        )?;
        Ok(())
    }
    fn put_into_sort(&mut self, term: Option<&[u8]>, count: i64) -> Result<(), SiftError> {
        if !self.pending_spool.is_null() {
            Self::red_op(
                self.rsinfo,
                7,
                false,
                0,
                0,
                term,
                RedOpArgs::new(count, &mut self.pending_spool, ptr::null_mut(), 0),
            )?;
        } else {
            Self::red_op(
                self.rsinfo,
                1,
                false,
                0,
                0,
                term,
                RedOpArgs::new(count, &mut self.sort_handle, ptr::null_mut(), 0),
            )?;
        }
        Ok(())
    }
    pub(crate) fn put(&mut self, term: &[u8], count: i64) -> Result<(), SiftError> {
        bm25a_facet_stat_inc(
            if self.partial {
                STAT_PARTIALS
            } else {
                STAT_EMITTED
            },
            1,
        );
        self.put_into_sort(Some(term), count)
    }
    fn fold(&mut self) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_FOLD);
        Self::red_op(
            self.rsinfo,
            2,
            true,
            0,
            0,
            None,
            RedOpArgs::new(0, &mut self.sort_handle, ptr::null_mut(), 0),
        )?;
        let mut next_spool = ptr::null_mut();
        Self::red_op(
            self.rsinfo,
            6,
            true,
            4096,
            0,
            None,
            RedOpArgs::new(0, &mut next_spool, ptr::null_mut(), 0),
        )?;
        let mut cur_term: Vec<u8> = Vec::new();
        let mut sum = 0i64;
        let mut buf = [0u8; SIFT_MAX_TERM_BYTES];
        loop {
            let (tlen, cnt, ok) = Self::red_op(
                self.rsinfo,
                3,
                false,
                0,
                0,
                None,
                RedOpArgs::new(0, &mut self.sort_handle, buf.as_mut_ptr(), buf.len() as i32),
            )?;
            if !ok {
                break;
            }
            check_interrupts()?;
            bm25a_facet_stat_inc(STAT_VISITS, 1);
            if sum > 0 {
                bm25a_facet_stat_inc(STAT_COMPARISONS, 1);
            }
            let slice = &buf[..(tlen.max(0) as usize).min(buf.len())];
            if sum == 0 || cur_term.as_slice() != slice {
                if sum > 0 {
                    Self::red_op(
                        self.rsinfo,
                        7,
                        false,
                        0,
                        0,
                        Some(&cur_term),
                        RedOpArgs::new(sum, &mut next_spool, ptr::null_mut(), 0),
                    )?;
                }
                cur_term.clear();
                cur_term.extend_from_slice(slice);
                sum = 0;
                bm25a_facet_stat_inc(STAT_EMITTED, 1);
            }
            sum += cnt;
        }
        if sum > 0 {
            Self::red_op(
                self.rsinfo,
                7,
                false,
                0,
                0,
                Some(&cur_term),
                RedOpArgs::new(sum, &mut next_spool, ptr::null_mut(), 0),
            )?;
        }
        Self::red_op(
            self.rsinfo,
            4,
            false,
            0,
            0,
            None,
            RedOpArgs::new(0, &mut self.sort_handle, ptr::null_mut(), 0),
        )?;
        self.sort_handle = ptr::null_mut();
        self.pending_spool = next_spool;
        self.begin_sort(false, 0)
    }
    pub(crate) fn finish(mut self, missing: i64) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_FACET_FINISH);
        if !self.pending_spool.is_null() {
            self.begin_sort(self.partial, 0)?;
        }
        if self.partial {
            self.fold()?;
        }
        if missing > 0 {
            bm25a_facet_stat_inc(STAT_NULLS, 1);
            self.put_into_sort(None, missing)?;
        }
        Self::red_op(
            self.rsinfo,
            2,
            false,
            0,
            0,
            None,
            RedOpArgs::new(0, &mut self.sort_handle, ptr::null_mut(), 0),
        )?;
        Self::red_op(
            self.rsinfo,
            5,
            false,
            0,
            self.lim,
            None,
            RedOpArgs::new(0, &mut self.sort_handle, ptr::null_mut(), 0),
        )?;
        self.sort_handle = ptr::null_mut();
        Ok(())
    }
}
impl Drop for FacetReduceState {
    fn drop(&mut self) {
        let rsinfo = self.rsinfo;
        for (op, slot) in [(4, &mut self.sort_handle), (10, &mut self.pending_spool)] {
            if !slot.is_null() {
                let _ = Self::red_op(
                    rsinfo,
                    op,
                    false,
                    0,
                    0,
                    None,
                    RedOpArgs::new(0, slot, ptr::null_mut(), 0),
                );
                *slot = ptr::null_mut();
            }
        }
    }
}
