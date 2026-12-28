use super::{SiftTermInfo, cb_call_bytes, cb_call_interrupts, cb_missing, cb_status_ok};
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::dict::driver::{
    DictEntryOut, DictIterState, DictReadHost, DictReaderState, DictWriteHost, DictWriterState,
    TermMatcherState,
};
use sift_host::SiftError;
#[derive(Copy, Clone, Debug)]
pub struct SiftDictWriteOps {
    pub write_dict:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub write_idx:
        Option<unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut SiftErrBuf) -> SiftStatus>,
    pub fst_add: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u64, *mut SiftErrBuf) -> SiftStatus,
    >,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDictReadOps {
    pub read_stream: Option<
        unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub unlock_stream: Option<unsafe extern "C" fn(*mut c_void)>,
    pub check_interrupts: Option<unsafe extern "C" fn(*mut SiftErrBuf) -> SiftStatus>,
    pub on_probe: Option<unsafe extern "C" fn()>,
    pub on_scan_block: Option<unsafe extern "C" fn()>,
    pub on_fst_bytes: Option<unsafe extern "C" fn(u64)>,
}
#[derive(Debug)]
pub struct RsDictWriter(DictWriterState);
#[derive(Debug)]
pub struct RsDictReader(DictReaderState);
#[derive(Debug)]
pub struct RsDictIter(DictIterState);
#[derive(Debug)]
pub struct RsTermMatcher(TermMatcherState);
fn errbuf_to_sift(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    SiftError::from_err_buf(st, eb)
}
fn c_info_to_meta(info: &SiftTermInfo) -> DecodedTermMeta {
    DecodedTermMeta {
        df: info.df,
        post_off: info.post_off,
        post_len: info.post_len,
        codec_len: info.codec_len,
        nnib: info.nnib,
        pos_len: info.pos_len,
        inline_pos_off: None,
        inline_keys: info.inline_keys,
        inline_tf: info.inline_tf,
        flags: info.flags,
        max_bound: info.max_bound,
    }
}
fn entry_to_c(entry: &DictEntryOut, buf: &[u8]) -> SiftTermInfo {
    let inline_pos = match entry.inline_pos_abs {
        Some(off) if off <= buf.len() => unsafe { buf.as_ptr().add(off) },
        _ => ptr::null(),
    };
    SiftTermInfo {
        df: entry.meta.df,
        ldf: entry.ldf,
        post_off: entry.meta.post_off,
        post_len: entry.meta.post_len,
        codec_len: entry.meta.codec_len,
        nnib: entry.meta.nnib,
        pos_len: entry.meta.pos_len,
        inline_pos,
        inline_keys: entry.meta.inline_keys,
        inline_tf: entry.meta.inline_tf,
        flags: entry.meta.flags,
        max_bound: entry.meta.max_bound,
        slot: entry.slot,
    }
}
struct WriteHostAdapter {
    ctx: *mut c_void,
    ops: SiftDictWriteOps,
}
impl DictWriteHost for WriteHostAdapter {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        cb_call_bytes(self.ops.write_dict, self.ctx, bytes, "write_dict")
    }
    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        cb_call_bytes(self.ops.write_idx, self.ctx, bytes, "write_idx")
    }
    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError> {
        if self.ops.fst_add.is_some() {
            super::cb_call_term_arg(self.ops.fst_add, self.ctx, term, block_id, "fst_add")?;
        }
        Ok(())
    }
}
struct ReadHostAdapter {
    ctx: *mut c_void,
    ops: SiftDictReadOps,
}
impl DictReadHost for ReadHostAdapter {
    fn read_stream(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self
            .ops
            .read_stream
            .ok_or_else(|| cb_missing("read_stream"))?;
        let mut eb = SiftErrBuf::default();
        cb_status_ok(
            unsafe { cb(self.ctx, off, dst.as_mut_ptr(), dst.len(), &mut eb) },
            &eb,
        )
    }
    fn unlock_stream(&mut self) {
        if let Some(cb) = self.ops.unlock_stream {
            unsafe { cb(self.ctx) };
        }
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        cb_call_interrupts(self.ops.check_interrupts)
    }
    fn on_probe(&mut self) {
        if let Some(cb) = self.ops.on_probe {
            unsafe { cb() };
        }
    }
    fn on_scan_block(&mut self) {
        if let Some(cb) = self.ops.on_scan_block {
            unsafe { cb() };
        }
    }
    fn on_fst_bytes(&mut self, bytes: u64) {
        if let Some(cb) = self.ops.on_fst_bytes {
            unsafe { cb(bytes) };
        }
    }
}
/* ---- Writer exports ---- */
pub fn sift_rs_dw_new(packed: bool, pos2: bool, fmt64: bool, post_end: u64) -> *mut RsDictWriter {
    Box::into_raw(Box::new(RsDictWriter(DictWriterState::new(
        packed, pos2, fmt64, post_end,
    ))))
}
pub unsafe fn sift_rs_dw_drop(w: *mut RsDictWriter) {
    if !w.is_null() {
        drop(unsafe { Box::from_raw(w) });
    }
}
#[derive(Debug)]
pub struct SiftRsDwAddArgs<'a0> {
    pub w: *mut RsDictWriter,
    pub ctx: *mut c_void,
    pub ops: &'a0 SiftDictWriteOps,
    pub term: *const c_char,
    pub len: c_int,
    pub info: *const SiftTermInfo,
    pub dict_max: u64,
    pub max_block_bytes: u32,
}
pub unsafe fn sift_rs_dw_add(
    SiftRsDwAddArgs {
        w,
        ctx,
        ops,
        term,
        len,
        info,
        dict_max,
        max_block_bytes,
    }: SiftRsDwAddArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (wr, ops_v, inf, tbytes) = (
            &mut (*w).0,
            *ops,
            &*info,
            opt_slice(term.cast::<u8>(), len.max(0) as usize),
        );
        let meta = c_info_to_meta(inf);
        let inline_pos = opt_slice(inf.inline_pos, inf.pos_len as usize);
        let mut host = WriteHostAdapter { ctx, ops: ops_v };
        wr.add(
            &mut host,
            tbytes,
            &meta,
            inline_pos,
            dict_max,
            max_block_bytes,
        )
    }
}
#[derive(Debug)]
pub struct SiftRsDwFinishArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub w: *mut RsDictWriter,
    pub ctx: *mut c_void,
    pub ops: *const SiftDictWriteOps,
    pub max_block_bytes: u32,
    pub nterms_out: &'a0 mut u64,
    pub nslots_out: &'a1 mut u32,
    pub dict_len_out: &'a2 mut u64,
    pub idx_len_out: &'a3 mut u64,
    pub root_ptr_out: &'a4 mut *const u64,
    pub root_n_out: &'a5 mut u32,
}
pub unsafe fn sift_rs_dw_finish(
    SiftRsDwFinishArgs {
        w,
        ctx,
        ops,
        max_block_bytes,
        nterms_out,
        nslots_out,
        dict_len_out,
        idx_len_out,
        root_ptr_out,
        root_n_out,
    }: SiftRsDwFinishArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (wr, ops_v) = (&mut (*w).0, *ops);
        let mut host = WriteHostAdapter { ctx, ops: ops_v };
        wr.flush_block(&mut host, max_block_bytes)?;
        *nterms_out = wr.nterms;
        *nslots_out = wr.nslots;
        *dict_len_out = wr.dict_len;
        *idx_len_out = wr.idx_bytes();
        *root_ptr_out = wr.root.as_ptr();
        *root_n_out = wr.root_count();
        Ok(())
    }
}
pub fn sift_rs_dw_nterms(w: &RsDictWriter) -> u64 {
    w.0.nterms
}
/* ---- Reader & Iterator exports ---- */
#[derive(Debug)]
pub struct SiftRsDrOpenArgs<'a0> {
    pub ctx: *mut c_void,
    pub ops: &'a0 SiftDictReadOps,
    pub dict_off: u64,
    pub dict_len: u64,
    pub idx_off: u64,
    pub idx_len: u64,
    pub root_off: u64,
    pub nroot: u32,
    pub nterms: u64,
    pub fmt64: bool,
    pub stream_end: u64,
    pub out: *mut *mut RsDictReader,
}
pub unsafe fn sift_rs_dr_open(
    SiftRsDrOpenArgs {
        ctx,
        ops,
        dict_off,
        dict_len,
        idx_off,
        idx_len,
        root_off,
        nroot,
        nterms,
        fmt64,
        stream_end,
        out,
    }: SiftRsDrOpenArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ops_v = *ops;
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let dr = DictReaderState::open(
            &mut host, dict_off, dict_len, idx_off, idx_len, root_off, nroot, nterms, fmt64,
            stream_end,
        )?;
        *out = Box::into_raw(Box::new(RsDictReader(dr)));
        Ok(())
    }
}
pub unsafe fn sift_rs_dr_drop(d: *mut RsDictReader) {
    if !d.is_null() {
        drop(unsafe { Box::from_raw(d) });
    }
}
pub fn sift_rs_dr_set_fmt11(d: &mut RsDictReader) {
    d.0.fmt11 = true;
}
pub fn sift_rs_dr_track_slots(d: &mut RsDictReader) {
    d.0.slots = true;
}
pub unsafe fn sift_rs_dr_fst_meta(
    d: &RsDictReader,
    fst_off_out: *mut u64,
    fst_len_out: *mut u64,
    nblocks_out: *mut u64,
) {
    unsafe {
        let dr = &d.0;
        for (slot, val) in [
            (fst_off_out, dr.fst_off),
            (fst_len_out, dr.fst_len),
            (nblocks_out, dr.nblocks),
        ] {
            sift_pg_base::guard::write_opt(slot, val);
        }
    }
}
pub unsafe fn sift_rs_dr_lookup(
    d: *mut RsDictReader,
    ctx: *mut c_void,
    ops: &SiftDictReadOps,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (dr, ops_v, tbytes) = (
            &mut (*d).0,
            *ops,
            opt_slice(term.cast::<u8>(), len.max(0) as usize),
        );
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let res = dr.lookup(&mut host, tbytes)?;
        match res {
            Some(entry) => {
                *info = entry_to_c(&entry, &dr.blk_buf);
                *found_out = true;
            }
            None => *found_out = false,
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_dr_samples(
    d: *mut RsDictReader,
    ctx: *mut c_void,
    ops: &SiftDictReadOps,
    max_samples: c_int,
    visit_try: Option<
        unsafe fn(*mut c_void, *const c_char, c_int, u64, u64, *mut SiftErrBuf) -> SiftStatus,
    >,
    visit_arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (dr, ops_v) = (&mut (*d).0, *ops);
        let cb = visit_try.ok_or_else(|| SiftError::invariant("missing sample callback"))?;
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        dr.samples(&mut host, max_samples.max(1) as usize, |t, post, cnt| {
            let mut eb = SiftErrBuf::default();
            let st = cb(
                visit_arg,
                t.as_ptr().cast::<c_char>(),
                t.len() as i32,
                post,
                cnt,
                &mut eb,
            );
            if st != SiftStatus::Ok {
                return Err(errbuf_to_sift(st, &eb));
            }
            Ok(())
        })
    }
}
pub struct SiftRsDrVisitBlockArgs<'a0, 'a1> {
    pub d: *const RsDictReader,
    pub ctx: *mut c_void,
    pub ops: &'a0 SiftDictReadOps,
    pub block_id: u64,
    pub match_try: Option<
        unsafe fn(*mut c_void, *const c_char, c_int, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub visit_try: Option<
        unsafe fn(
            *mut c_void,
            *const c_char,
            c_int,
            *const SiftTermInfo,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub cb_arg: *mut c_void,
    pub cont_out: &'a1 mut bool,
    pub err: *mut SiftErrBuf,
}
impl core::fmt::Debug for SiftRsDrVisitBlockArgs<'_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsDrVisitBlockArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_dr_visit_block(
    SiftRsDrVisitBlockArgs {
        d,
        ctx,
        ops,
        block_id,
        match_try,
        visit_try,
        cb_arg,
        cont_out,
        err,
    }: SiftRsDrVisitBlockArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let (dr, ops_v) = (&(*d).0, *ops);
            let mcb = match_try.ok_or_else(|| SiftError::invariant("missing match_try"))?;
            let vcb = visit_try.ok_or_else(|| SiftError::invariant("missing visit_try"))?;
            let mut host = ReadHostAdapter { ctx, ops: ops_v };
            let mut buf = Vec::new();
            let cont = dr.visit_block_matching(
                &mut host,
                block_id,
                &mut buf,
                |t| {
                    let (mut ok, mut eb) = (false, SiftErrBuf::default());
                    let st = mcb(
                        cb_arg,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as i32,
                        &mut ok,
                        &mut eb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(errbuf_to_sift(st, &eb));
                    }
                    Ok(ok)
                },
                |t, entry, blk_buf| {
                    let info = entry_to_c(entry, blk_buf);
                    let (mut keep, mut eb) = (true, SiftErrBuf::default());
                    let st = vcb(
                        cb_arg,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as i32,
                        &info,
                        &mut keep,
                        &mut eb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(errbuf_to_sift(st, &eb));
                    }
                    Ok(keep)
                },
            )?;
            *cont_out = cont;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_di_open(
    d: *mut RsDictReader,
    ctx: *mut c_void,
    ops: &SiftDictReadOps,
    lo: *const c_char,
    lolen: c_int,
    out: *mut *mut RsDictIter,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (dr, ops_v) = (&mut (*d).0, *ops);
        let lo_opt = if lo.is_null() {
            None
        } else {
            Some(opt_slice(lo.cast::<u8>(), lolen.max(0) as usize))
        };
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let iter = DictIterState::open(dr, &mut host, lo_opt)?;
        *out = Box::into_raw(Box::new(RsDictIter(iter)));
        Ok(())
    }
}
pub unsafe fn sift_rs_di_drop(it: *mut RsDictIter) {
    if !it.is_null() {
        drop(unsafe { Box::from_raw(it) });
    }
}
pub struct SiftRsDiNextArgs<'a0> {
    pub it: *mut RsDictIter,
    pub d: *mut RsDictReader,
    pub ctx: *mut c_void,
    pub ops: &'a0 SiftDictReadOps,
    pub hi: *const c_char,
    pub hilen: c_int,
    pub skip_try: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *mut *const c_char,
            *mut c_int,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    pub skip_arg: *mut c_void,
    pub term_out: *mut *const c_char,
    pub len_out: *mut c_int,
    pub info_out: *mut SiftTermInfo,
    pub has_out: *mut bool,
}
impl core::fmt::Debug for SiftRsDiNextArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsDiNextArgs").finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_di_next(
    SiftRsDiNextArgs {
        it,
        d,
        ctx,
        ops,
        hi,
        hilen,
        skip_try,
        skip_arg,
        term_out,
        len_out,
        info_out,
        has_out,
    }: SiftRsDiNextArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (itr, dr, ops_v) = (&mut (*it).0, &mut (*d).0, *ops);
        let hi_opt = if hi.is_null() {
            None
        } else {
            Some(opt_slice(hi.cast::<u8>(), hilen.max(0) as usize))
        };
        let mut host = ReadHostAdapter { ctx, ops: ops_v };
        let res = if let Some(scb) = skip_try {
            itr.next_skipping(
                dr,
                &mut host,
                hi_opt,
                Some(|t: &[u8]| {
                    let mut next_p = ptr::null();
                    let mut next_len: c_int = 0;
                    let (mut did_skip, mut eb) = (false, SiftErrBuf::default());
                    let st = scb(
                        skip_arg,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as i32,
                        &mut next_p,
                        &mut next_len,
                        &mut did_skip,
                        &mut eb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(errbuf_to_sift(st, &eb));
                    }
                    if !did_skip {
                        return Ok(None);
                    }
                    if next_len <= 0 || next_p.is_null() {
                        return Ok(Some(Vec::new()));
                    }
                    let slice = opt_slice(next_p.cast::<u8>(), next_len as usize);
                    Ok(Some(slice.to_vec()))
                }),
            )?
        } else {
            itr.next_skipping::<_, fn(&[u8]) -> Result<Option<Vec<u8>>, SiftError>>(
                dr, &mut host, hi_opt, None,
            )?
        };
        match res {
            Some(entry) => {
                *info_out = entry_to_c(&entry, &itr.blk_buf);
                *term_out = itr.term_buf.as_ptr().cast::<c_char>();
                *len_out = itr.term_len as i32;
                *has_out = true;
            }
            None => *has_out = false,
        }
        Ok(())
    }
}
/* ---- TermMatcher exports ---- */
pub unsafe fn sift_rs_tm_new(
    kind: c_int,
    text: *const c_char,
    textlen: c_int,
    field_num: u8,
    raw_pfx: *const c_char,
    raw_pfx_len: c_int,
    out: *mut *mut RsTermMatcher,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (t, pfx) = (
            opt_slice(text.cast::<u8>(), textlen.max(0) as usize),
            opt_slice(raw_pfx.cast::<u8>(), raw_pfx_len.max(0) as usize),
        );
        let tm = TermMatcherState::new(kind, t, field_num, pfx)?;
        *out = Box::into_raw(Box::new(RsTermMatcher(tm)));
        Ok(())
    }
}
pub unsafe fn sift_rs_tm_drop(m: *mut RsTermMatcher) {
    if !m.is_null() {
        drop(unsafe { Box::from_raw(m) });
    }
}
fn write_opt_cstr(opt: Option<&[u8]>, ptr_out: *mut *const c_char, len_out: &mut c_int) {
    unsafe {
        match opt {
            Some(s) => {
                *ptr_out = s.as_ptr().cast::<c_char>();
                *len_out = s.len() as i32;
            }
            None => {
                *ptr_out = ptr::null();
                *len_out = 0;
            }
        }
    }
}
pub unsafe fn sift_rs_tm_bounds(
    m: *const RsTermMatcher,
    lo_out: *mut *const c_char,
    lolen_out: *mut c_int,
    hi_out: *mut *const c_char,
    hilen_out: *mut c_int,
) {
    unsafe {
        let tm = &(*m).0;
        write_opt_cstr(Some(tm.lo.as_slice()), lo_out, &mut *(lolen_out));
        write_opt_cstr(tm.hi.as_deref(), hi_out, &mut *(hilen_out));
    }
}
pub fn sift_rs_tm_field(m: &RsTermMatcher) -> c_char {
    m.0.field as c_char
}
pub fn sift_rs_tm_skips(m: &RsTermMatcher) -> bool {
    m.0.skips
}
pub unsafe fn sift_rs_tm_strip(
    m: &RsTermMatcher,
    term: *const c_char,
    len: c_int,
    stripped_out: &mut *const c_char,
    slen_out: &mut c_int,
) -> bool {
    unsafe {
        let (tm, tbytes) = (&m.0, opt_slice(term.cast::<u8>(), len.max(0) as usize));
        match tm.strip_for_match(tbytes) {
            Some(s) => {
                *stripped_out = s.as_ptr().cast::<c_char>();
                *slen_out = s.len() as i32;
                true
            }
            None => false,
        }
    }
}
pub unsafe fn sift_rs_tm_finish_skip(
    m: *mut RsTermMatcher,
    term: *const c_char,
    len: c_int,
    dead: c_int,
    next_out: *mut *const c_char,
    nextlen_out: *mut c_int,
) -> bool {
    unsafe {
        let (tm, tbytes) = (
            &mut (*m).0,
            opt_slice(term.cast::<u8>(), len.max(0) as usize),
        );
        if dead <= 0 {
            return false;
        }
        let res = tm.finish_skip(tbytes, dead as usize);
        write_opt_cstr(res, next_out, &mut *(nextlen_out));
        true
    }
}
