use super::SiftCur;
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::SiftBmw128 as SafeBmw128;
use sift_bm25::posting::stream_driver::{PostStreamHost, PostStreamState, StreamPhase};
use sift_bm25::posting::tf::{CGroupBounds, CTfPos};
use sift_host::SiftError;
#[derive(Debug)]
pub struct RsPostStream(PostStreamState);
#[derive(Copy, Clone, Debug)]
pub struct SiftPostStreamOps {
    pub read_bytes: Option<
        unsafe extern "C" fn(*mut c_void, u64, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub check_interrupts: Option<unsafe extern "C" fn(*mut SiftErrBuf) -> SiftStatus>,
    pub on_phase: Option<unsafe extern "C" fn(c_int)>,
    pub on_meta_bytes: Option<unsafe extern "C" fn(usize)>,
    pub on_meta_decoded: Option<unsafe extern "C" fn(u32)>,
    pub on_resident_groups: Option<unsafe extern "C" fn(u32)>,
    pub on_stream_group: Option<unsafe extern "C" fn()>,
    pub on_stream_bytes: Option<unsafe extern "C" fn(*mut c_void, usize)>,
    pub on_tf_decode: Option<unsafe extern "C" fn(bool, u32)>,
    pub tf_decode:
        Option<unsafe extern "C" fn(*mut u8, *const u8, *const u8, *const u8, *mut CTfPos, u32)>,
    pub bmw128_ub_scan: Option<unsafe extern "C" fn(*const u8, u32, f32, f32, f32) -> f32>,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPostStreamOpenOut {
    pub ng: u32,
    pub nbmw: u32,
    pub poslen: u64,
    pub nck: u32,
    pub is_list: bool,
    pub list_ob: u8,
    pub list_w: u32,
    pub plen: u64,
}
fn errbuf_to_sift(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    SiftError::from_err_buf(st, eb)
}
struct HostAdapter {
    ctx: *mut c_void,
    ops: SiftPostStreamOps,
    tf_out: *mut u8,
}
impl PostStreamHost for HostAdapter {
    fn read_bytes(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let cb = self
            .ops
            .read_bytes
            .ok_or_else(|| SiftError::invariant("missing read_bytes"))?;
        let mut eb = SiftErrBuf::default();
        let st = unsafe { cb(self.ctx, off, dst.as_mut_ptr(), dst.len(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(errbuf_to_sift(st, &eb));
        }
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        if let Some(cb) = self.ops.check_interrupts {
            let mut eb = SiftErrBuf::default();
            let st = unsafe { cb(&mut eb) };
            if st != SiftStatus::Ok {
                return Err(errbuf_to_sift(st, &eb));
            }
        }
        Ok(())
    }
    fn on_phase(&mut self, phase: StreamPhase) {
        if let Some(cb) = self.ops.on_phase {
            let code = match phase {
                StreamPhase::WindowScores => 0,
                StreamPhase::StreamScores => 1,
                StreamPhase::WindowSeek => 2,
                StreamPhase::ExpandBounds => 3,
                StreamPhase::PostWindowSeek => 4,
                StreamPhase::PostOpenStream => 5,
            };
            unsafe { cb(code) };
        }
    }
    fn on_meta_bytes(&mut self, bytes: usize) {
        if let Some(cb) = self.ops.on_meta_bytes {
            unsafe { cb(bytes) };
        }
    }
    fn on_meta_decoded(&mut self, n: u32) {
        if let Some(cb) = self.ops.on_meta_decoded {
            unsafe { cb(n) };
        }
    }
    fn on_resident_groups(&mut self, n: u32) {
        if let Some(cb) = self.ops.on_resident_groups {
            unsafe { cb(n) };
        }
    }
    fn on_stream_group(&mut self) {
        if let Some(cb) = self.ops.on_stream_group {
            unsafe { cb() };
        }
    }
    fn on_stream_bytes(&mut self, bytes: usize) {
        if let Some(cb) = self.ops.on_stream_bytes {
            unsafe { cb(self.ctx, bytes) };
        }
    }
    fn on_tf_decode(&mut self, is_block: bool, cnt: u32) {
        if let Some(cb) = self.ops.on_tf_decode {
            unsafe { cb(is_block, cnt) };
        }
    }
    fn decode_tf(&mut self, l1: &[u8], nib: &[u8], esc: &[u8], pos: &mut CTfPos, cnt: u32) {
        if let Some(cb) = self.ops.tf_decode {
            unsafe {
                cb(
                    self.tf_out,
                    l1.as_ptr(),
                    nib.as_ptr(),
                    esc.as_ptr(),
                    pos,
                    cnt,
                );
            }
        }
    }
    fn bmw128_ub_scan(
        &mut self,
        arr: &[SafeBmw128],
        k1_1mb: f32,
        k1_b_inv: f32,
        w_scale: f32,
    ) -> f32 {
        let Some(cb) = self.ops.bmw128_ub_scan else {
            return 0.0;
        };
        let mut raw = [0u8; 64 * 4];
        let n = arr.len().min(64);
        for i in 0..n {
            raw[i * 4..(i + 1) * 4].copy_from_slice(&arr[i].to_le_bytes());
        }
        unsafe { cb(raw.as_ptr(), n as u32, k1_1mb, k1_b_inv, w_scale) }
    }
}
impl HostAdapter {
    fn new(ctx: *mut c_void, ops: SiftPostStreamOps) -> Self {
        Self {
            ctx,
            ops,
            tf_out: core::ptr::null_mut(),
        }
    }
}
#[derive(Debug)]
pub struct SiftRsPsOpenArgs<'a0> {
    pub ctx: *mut c_void,
    pub ops: &'a0 SiftPostStreamOps,
    pub post_off: u64,
    pub blob_len: u64,
    pub codec_len: u64,
    pub df: u32,
    pub nnib: u32,
    pub pos_len: u64,
    pub flags: u8,
    pub meta_out: *mut SiftPostStreamOpenOut,
    pub out: *mut *mut RsPostStream,
}
pub unsafe fn sift_rs_ps_open(
    SiftRsPsOpenArgs {
        ctx,
        ops,
        post_off,
        blob_len,
        codec_len,
        df,
        nnib,
        pos_len,
        flags,
        meta_out,
        out,
    }: SiftRsPsOpenArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ops_v = *ops;
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let (st, meta) = PostStreamState::open(
            &mut host, post_off, blob_len, codec_len, df, nnib, pos_len, flags,
        )?;
        *meta_out = SiftPostStreamOpenOut {
            ng: meta.ng,
            nbmw: meta.nbmw,
            poslen: meta.poslen,
            nck: meta.nck,
            is_list: meta.is_list,
            list_ob: meta.list_ob,
            list_w: meta.list_w,
            plen: meta.plen,
        };
        *out = Box::into_raw(Box::new(RsPostStream(st)));
        Ok(())
    }
}
pub unsafe fn sift_rs_ps_clone(src: *const RsPostStream) -> *mut RsPostStream {
    let cloned = unsafe { (*src).0.clone_fresh() };
    Box::into_raw(Box::new(RsPostStream(cloned)))
}
pub unsafe fn sift_rs_ps_drop(s: *mut RsPostStream) {
    if !s.is_null() {
        drop(unsafe { Box::from_raw(s) });
    }
}
pub fn sift_rs_ps_is_list(s: &RsPostStream) -> bool {
    s.0.is_list
}
pub fn sift_rs_ps_nwin(s: &RsPostStream) -> u32 {
    s.0.nwin
}
pub fn sift_rs_ps_nrows(s: &RsPostStream) -> u32 {
    s.0.nrows
}
pub fn sift_rs_ps_groups_off(s: &RsPostStream) -> u64 {
    s.0.groups
}
pub fn sift_rs_ps_plen(s: &RsPostStream) -> u64 {
    s.0.plen
}
pub fn sift_rs_ps_fmt11_bytes(s: &RsPostStream) -> u64 {
    s.0.fmt11_bytes()
}
pub unsafe fn sift_rs_ps_rewind_list(s: &mut RsPostStream, ob_out: *mut u8, w_out: &mut u32) {
    unsafe {
        s.0.list_span_idx = 0;
        *ob_out = s.0.list_ob;
        *w_out = s.0.list_w;
    }
}
pub unsafe fn sift_rs_ps_window_bound(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: &SiftPostStreamOps,
    i: u32,
    out: &mut *const CGroupBounds,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (st, ops_v) = (&mut (*s).0, *ops);
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let slot = st.ensure_window(&mut host, i)?;
        let w = &st.win[slot];
        let p = &w.bounds[(i - w.first) as usize] as *const CGroupBounds;
        *out = p;
        Ok(())
    }
}
pub fn sift_rs_ps_window_max_bound(
    s: &RsPostStream,
    ctx: *mut c_void,
    ops: &SiftPostStreamOps,
    win: u32,
    out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let (st, ops_v) = (&s.0, *ops);
    let mut host = HostAdapter::new(ctx, ops_v);
    let v = st.window_max_bound(&mut host, win)?;
    *out = v;
    Ok(())
}
pub unsafe fn sift_rs_ps_window_seek(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: &SiftPostStreamOps,
    start: u32,
    gid: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (st, ops_v) = (&mut (*s).0, *ops);
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let idx = st.window_seek_gid(&mut host, start, gid)?;
        *out = idx;
        Ok(())
    }
}
pub unsafe fn sift_rs_ps_locate(
    s: *mut RsPostStream,
    cur: *mut SiftCur,
    ctx: *mut c_void,
    ops: &SiftPostStreamOps,
    start: u32,
    gid: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (st, ops_v) = (&mut (*s).0, *ops);
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let idx = st.window_seek_gid(&mut host, start, gid)?;
        if idx < st.ng {
            let slot = st.ensure_window(&mut host, idx)?;
            let w = &st.win[slot];
            let wide = st.wide;
            (*cur).u.gr.first = w.first;
            (*cur).u.gr.key = w.key.as_ptr();
            (*cur).u.gr.base = w.base.as_ptr();
            (*cur).u.gr.poff_is_64 = u8::from(wide);
            (*cur).u.gr.poff = w.poff32.as_ptr();
            (*cur).u.gr.poff64 = w.poff64.as_ptr().cast::<u8>();
        }
        *out = idx;
        Ok(())
    }
}
pub unsafe fn sift_rs_ps_group_read(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: &SiftPostStreamOps,
    off: u64,
    len: u32,
    out: &mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (st, ops_v) = (&mut (*s).0, *ops);
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        let slice = st.read_group_payload(&mut host, off, len)?;
        *out = slice.as_ptr();
        Ok(())
    }
}
pub unsafe fn sift_rs_ps_group_all_tf1(
    s: *mut RsPostStream,
    ctx: *mut c_void,
    ops: &SiftPostStreamOps,
    gr_i: u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (st, ops_v) = (&mut (*s).0, *ops);
        let mut host = HostAdapter::new(ctx, ops_v);
        let v = st.group_all_tf1(&mut host, gr_i)?;
        *out = v;
        Ok(())
    }
}
pub(crate) struct SiftRsPsTfRangeArgs<'a0, 'a1> {
    pub(crate) s: *mut RsPostStream,
    pub(crate) ctx: *mut c_void,
    pub(crate) ops: &'a0 SiftPostStreamOps,
    pub(crate) gr_i: u32,
    pub(crate) base: u32,
    pub(crate) n: u32,
    pub(crate) blk_rank: u32,
    pub(crate) blk_cnt: u32,
    pub(crate) tf_out: *mut u8,
    pub(crate) is_block: bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_ps_tf_range(
    SiftRsPsTfRangeArgs {
        s,
        ctx,
        ops,
        gr_i,
        base,
        n,
        blk_rank,
        blk_cnt,
        tf_out,
        is_block,
        err,
    }: SiftRsPsTfRangeArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let (st, ops_v) = (&mut (*s).0, *ops);
            let mut host = HostAdapter {
                ctx,
                ops: ops_v,
                tf_out,
            };
            st.decode_tf_range(&mut host, gr_i, base, n, blk_rank, blk_cnt, is_block)
        };
        crate::guard::run_ffi(err, _f)
    }
}
#[derive(Debug)]
pub struct SiftRsPsBmw128UbArgs<'a0, 'a1, 'a2> {
    pub s: &'a0 RsPostStream,
    pub ctx: *mut c_void,
    pub ops: &'a1 SiftPostStreamOps,
    pub rank_lo: u32,
    pub rank_hi: u32,
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub w_scale: f32,
    pub out: &'a2 mut f32,
}
pub unsafe fn sift_rs_ps_bmw128_ub(
    SiftRsPsBmw128UbArgs {
        s,
        ctx,
        ops,
        rank_lo,
        rank_hi,
        k1,
        b,
        avgdl,
        w_scale,
        out,
    }: SiftRsPsBmw128UbArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let (st, ops_v) = (&s.0, *ops);
    let mut host = HostAdapter {
        ctx,
        ops: ops_v,
        tf_out: core::ptr::null_mut(),
    };
    let v = st.bmw128_ub(&mut host, rank_lo, rank_hi, k1, b, avgdl, w_scale)?;
    *out = v;
    Ok(())
}
pub(crate) unsafe fn sift_rs_ps_list_seek(
    s: *mut RsPostStream,
    cur: *mut SiftCur,
    ctx: *mut c_void,
    ops: &SiftPostStreamOps,
    target: u32,
    ls_seek_try: Option<
        unsafe fn(
            *mut SiftCur,
            u32,
            *mut *const sift_pg_core::bm25::simd::SiftGrp,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    out_grp: &mut *const sift_pg_core::bm25::simd::SiftGrp,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (st, ops_v) = (&mut (*s).0, *ops);
        let seek_cb = ls_seek_try.ok_or_else(|| SiftError::invariant("missing ls_seek_try"))?;
        if (*cur).state == 2 {
            *out_grp = core::ptr::null();
            return Ok(());
        }
        if (*cur).state == 1 && (*cur).g.gid >= target {
            *out_grp = &(*cur).g;
            return Ok(());
        }
        let mut host = HostAdapter {
            ctx,
            ops: ops_v,
            tf_out: core::ptr::null_mut(),
        };
        loop {
            let cur_sp = if st.list_span_idx > 0 {
                st.list_span_idx - 1
            } else {
                0
            };
            let sp = st.list_seek_target_span(&mut host, target)?;
            if st.list_span_idx == 0 || sp > cur_sp {
                let slice = st.load_list_spans(&mut host, sp, sp)?;
                bind_list_span(&mut *(cur), &st.payload, slice.len, slice.prev, slice.n);
            }
            let mut g = core::ptr::null();
            let mut eb = SiftErrBuf::default();
            let rc = seek_cb(cur, target, &mut g, &mut eb);
            if rc != SiftStatus::Ok {
                return Err(errbuf_to_sift(rc, &eb));
            }
            if g.is_null() {
                if st.list_span_hi < st.df {
                    let next_sp = st.list_span_idx;
                    let slice = st.load_list_spans(&mut host, next_sp, next_sp)?;
                    bind_list_span(&mut *(cur), &st.payload, slice.len, slice.prev, slice.n);
                    continue;
                }
                (*cur).state = 2;
                *out_grp = core::ptr::null();
                return Ok(());
            }
            let (at_end, gid) = ((*cur).u.ls.i == (*cur).u.ls.n, (*g).gid);
            if at_end
                && st.list_span_hi < st.df
                && let Some(slice) = st.list_extend_spans_for_gid(&mut host, gid)?
            {
                bind_list_span(&mut *(cur), &st.payload, slice.len, slice.prev, slice.n);
                let mut g2 = core::ptr::null();
                let rc2 = seek_cb(cur, gid, &mut g2, &mut eb);
                if rc2 != SiftStatus::Ok {
                    return Err(errbuf_to_sift(rc2, &eb));
                }
                if g2.is_null() {
                    return Err(SiftError::corrupt_index(format!(
                        "sift: term blob at {} does not match its dictionary entry",
                        st.post_off
                    )));
                }
            }
            (*cur).g.base += st.list_span_lo;
            *out_grp = &(*cur).g;
            return Ok(());
        }
    }
}
fn bind_list_span(cur: &mut SiftCur, payload: &[u8], len: usize, prev: u64, n: u32) {
    unsafe {
        let p = payload.as_ptr();
        cur.u.ls.p = p;
        cur.u.ls.end = p.add(len);
        cur.u.ls.prev = prev;
        cur.u.ls.n = n;
        cur.u.ls.i = 0;
        cur.u.ls.bi = 0;
        cur.u.ls.cstart = 0;
        cur.u.ls.bn = 0;
        cur.u.ls.ck = 0;
        cur.u.ls.cb.cnt = 0;
        cur.state = 0;
    }
}
