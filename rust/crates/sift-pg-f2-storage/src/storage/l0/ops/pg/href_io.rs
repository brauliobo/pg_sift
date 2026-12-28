use crate::f2::manifest::fsm::rt_release::release_inner;
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::consts::SIFT_L0_FRESH_MAX;
use crate::f2::storage::build::bl::{SiftF2BlReq, bl_fast, bl_op};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::common::err_from_buf;
pub use crate::f2::storage::l0::del::pend::CMetaNew;
use crate::f2::storage::l0::gc_retire::sift_l0_gc_submit;
use crate::f2::storage::l0::ops::href_fetch::{CHrefHeap, CHrefTuple, CHrefVis};
use crate::f2::storage::l0::ops::shard_dir::{CL0PageIO, sift_r3_l0_shard_apply};
use crate::f2::storage::l0::uniq::CL0HeapRef;
use crate::f2::storage::part::base::format_abi::sift_r3_pf_page_init_part;
use crate::f2::storage::root::stor::stor_globals;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
pub use sift_pg_table::types::CSiftXlog;
/// C-ABI mirror of `SiftHrefIo` (632 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CHrefIo {
    pub rel: *mut HostRel,
    pub part_id: u32,
    pub _pad0: u32,
    pub x: CSiftXlog,
    pub rd: c_int,
    pub _pad1: u32,
    pub fresh: [CMetaNew; SIFT_L0_FRESH_MAX],
    pub nfresh: c_int,
    pub _pad2: u32,
    pub spare: [CMetaNew; SIFT_L0_FRESH_MAX],
    pub nspare: c_int,
    pub bare: [u32; SIFT_L0_FRESH_MAX],
    pub nbare: c_int,
    pub io: CL0PageIO,
}
sift_pg_base::from_zeros!(CHrefIo);
impl CHrefIo {
    pub fn zero() -> Self {
        FromZeros::new_zeroed()
    }
}
const _: () = assert!(size_of::<CHrefIo>() == 632);
/* ---- Rust SiftL0PageIO vtable for SiftHrefIo ---- */
fn bl_buf_blkno(buf: c_int) -> u32 {
    let mut r = SiftF2BlReq::default().with_i32s([2, 16, buf]);
    unsafe { bl_fast(2, &mut r) };
    r.u32s[0]
}
unsafe fn bl_flag(mut r: SiftF2BlReq, out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.i32s[2] != 0;
    }
    st
}
pub(crate) use crate::f2::storage::build::du::unlock_release_buf as bl_unlock_rel_buf;
fn fresh_idx(h: &CHrefIo, blk: u32) -> usize {
    for i in 0..h.nfresh as usize {
        if h.fresh[i].blk == blk {
            return i;
        }
    }
    panic!("a page of the references was formatted that its writer did not take");
}
unsafe extern "C" fn rs_href_alloc(ctx: *mut c_void) -> u32 {
    unsafe {
        let h = &mut *ctx.cast::<CHrefIo>();
        let res = crate::f2::storage::l0::del::pg::meta_new_inner(h.rel, ptr::null_mut());
        let m = match res {
            Ok(m) => m,
            Err(e) => {
                crate::f2::storage::common::pg_rs_call(h.rel, |eb| {
                    unit_to_status(Err(e.clone()), eb)
                });
                unreachable!()
            }
        };
        let idx = h.nfresh as usize;
        h.fresh[idx] = CMetaNew {
            blk: m.blk,
            _pad: 0,
            gen_id: m.gen_id,
        };
        h.nfresh += 1;
        m.blk
    }
}
unsafe extern "C" fn rs_href_alloc_pooled(ctx: *mut c_void, blks: *mut u32, n: c_int) -> bool {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    if h.nspare >= n {
        for i in 0..n as usize {
            h.nspare -= 1;
            let f = h.spare[h.nspare as usize];
            h.fresh[h.nfresh as usize] = f;
            h.nfresh += 1;
            unsafe { *blks.add(i) = f.blk };
        }
        return true;
    }
    if (h.nbare + n) as usize > SIFT_L0_FRESH_MAX {
        return false;
    }
    let mut r1 = crate::f2::storage::build::bl::bl_req(0, 9, h.rel.cast(), blks.cast());
    r1.i32s[2] = n;
    unsafe { crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut r1, eb)) };
    if r1.i32s[3] == 0 {
        return false;
    }
    unsafe {
        ptr::copy_nonoverlapping(blks, h.bare.as_mut_ptr().add(h.nbare as usize), n as usize);
    }
    h.nbare += n;
    let mut r2 = crate::f2::storage::build::bl::bl_req(0, 10, h.rel.cast(), blks.cast());
    r2.i32s[2] = n;
    unsafe { crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut r2, eb)) };
    if r2.i32s[3] == 0 {
        return false;
    }
    h.nbare -= n;
    let gen0 = r2.u64s[0];
    for i in 0..n as usize {
        h.fresh[h.nfresh as usize] = CMetaNew {
            blk: unsafe { *blks.add(i) },
            _pad: 0,
            gen_id: gen0 + (i as u64),
        };
        h.nfresh += 1;
    }
    true
}
unsafe extern "C" fn rs_href_release(ctx: *mut c_void, blocks: *const u32, n: c_int) {
    unsafe {
        let h = &*ctx.cast::<CHrefIo>();
        let mut exts = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n.max(0) as usize {
            exts.push(sift_abi::ffi::CSiftExtent {
                start: *blocks.add(i),
                nblocks: 1,
            });
        }
        let fxid = sift_r3_l0h_next_fxid();
        let res = release_inner(h.rel, &exts, fxid);
        drop(exts);
        if let Err(e) = res {
            crate::f2::storage::common::pg_rs_call(h.rel, |eb| unit_to_status(Err(e.clone()), eb));
        }
    }
}
unsafe extern "C" fn rs_href_begin(ctx: *mut c_void) {
    unsafe {
        let h = &mut *ctx.cast::<CHrefIo>();
        let mut r = SiftF2BlReq::default()
            .with_i32s([1, 3, 0])
            .ptrs((h.rel, &raw mut h.x));
        crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut r, eb));
    }
}
unsafe extern "C" fn rs_href_abort(ctx: *mut c_void) {
    unsafe {
        let h = &mut *ctx.cast::<CHrefIo>();
        let mut r = SiftF2BlReq::default().with_i32s([2, 8]).p(0, &raw mut h.x);
        bl_fast(2, &mut r);
    }
}
unsafe extern "C" fn rs_href_page(
    ctx: *mut c_void,
    blk: u32,
    ptype: u16,
    full: bool,
) -> *mut c_char {
    unsafe {
        let h = &mut *ctx.cast::<CHrefIo>();
        let xn = h.x.n.max(0) as usize;
        for i in 0..xn {
            if bl_buf_blkno(h.x.buf[i]) == blk {
                return h.x.page[i];
            }
        }
        let mut br = SiftF2BlReq::default()
            .with_i32s([1, 2, if full { 0 } else { 2 }, i32::from(!full)])
            .with_u32s([blk, h.part_id, u32::from(ptype)])
            .p(0, h.rel);
        crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut br, eb));
        let mut xr = SiftF2BlReq::default()
            .with_i32s([1, 3, 1, br.i32s[4], i32::from(full)])
            .ptrs((h.rel, &raw mut h.x));
        crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut xr, eb));
        let pg = xr.p[2].cast::<c_char>();
        if full {
            let idx = fresh_idx(h, blk);
            sift_r3_pf_page_init_part(pg, ptype, h.fresh[idx].gen_id, h.part_id);
        }
        pg
    }
}
unsafe extern "C" fn rs_href_done(ctx: *mut c_void) {
    unsafe {
        let h = &mut *ctx.cast::<CHrefIo>();
        let mut r = SiftF2BlReq::default()
            .with_i32s([1, 3, 3])
            .ptrs((h.rel, &raw mut h.x));
        crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut r, eb));
        let xn = h.x.n.max(0) as usize;
        for i in 0..xn {
            if h.x.full[i] {
                let blk = bl_buf_blkno(h.x.buf[i]);
                let at = fresh_idx(h, blk);
                h.nfresh -= 1;
                h.fresh[at] = h.fresh[h.nfresh as usize];
            }
        }
        let mut r2 = SiftF2BlReq::default()
            .with_i32s([1, 3, 4])
            .ptrs((h.rel, &raw mut h.x));
        crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut r2, eb));
    }
}
unsafe extern "C" fn rs_href_rdlock(ctx: *mut c_void, blk: u32, ptype: u16) -> *const c_char {
    unsafe {
        let h = &mut *ctx.cast::<CHrefIo>();
        let mut br = SiftF2BlReq::default()
            .with_i32s([1, 2, 1, 0])
            .with_u32s([blk, h.part_id, u32::from(ptype)])
            .p(0, h.rel);
        let ho = stor_globals().u32s[2];
        crate::f2::storage::common::pg_rs_call(h.rel, |eb| bl_op(5, &mut br, eb));
        let buf = br.i32s[4];
        let pg = br.p[1].cast::<c_char>();
        let mut eb = SiftErrBuf::default();
        let st = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_expect_try(
            h.rel, pg, blk, ptype, 0, h.part_id, &mut eb,
        );
        if st != SiftStatus::Ok {
            let mut z = [0u8; 80];
            let mut cr = SiftF2BlReq::default();
            cr.i32s[0] = 2;
            cr.i32s[1] = 7;
            cr.p[0] = z.as_mut_ptr().cast();
            cr.u32s[0] = ho;
            cr.i32s[2] = buf;
            bl_fast(2, &mut cr);
            let e = err_from_buf(st, &eb);
            crate::f2::storage::common::pg_rs_call(h.rel, |e2| unit_to_status(Err(e.clone()), e2));
        }
        h.rd = buf;
        pg
    }
}
unsafe extern "C" fn rs_href_rdunlock(ctx: *mut c_void, _blk: u32) {
    let h = unsafe { &mut *ctx.cast::<CHrefIo>() };
    bl_unlock_rel_buf(h.rd);
    h.rd = 0;
}
pub unsafe fn sift_r3_l0h_href_io_init(h_raw: *mut c_void, rel: *mut HostRel, part_id: u32) {
    let h = unsafe { &mut *h_raw.cast::<CHrefIo>() };
    *h = CHrefIo::zero();
    h.rel = rel;
    h.part_id = part_id;
    h.rd = 0;
    h.io = CL0PageIO {
        ctx: h_raw,
        alloc: Some(rs_href_alloc),
        alloc_pooled: Some(rs_href_alloc_pooled),
        release: Some(rs_href_release),
        record_begin: Some(rs_href_begin),
        record_page: Some(rs_href_page),
        record_done: Some(rs_href_done),
        record_abort: Some(rs_href_abort),
        read_lock: Some(rs_href_rdlock),
        read_unlock: Some(rs_href_rdunlock),
    };
}
pub unsafe fn sift_r3_l0h_rel_has_index(rel: *mut HostRel) -> bool {
    let mut r = SiftF2BlReq::default().with_i32s([1, 15]).p(0, rel);
    unsafe { bl_fast(2, &mut r) };
    r.i32s[2] != 0
}
pub unsafe fn sift_r3_l0h_request_flush_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 5;
    r.i32s[2] = i32::from(wake_backoff);
    r.p[0] = rel.cast();
    r.u64s[0] = part_id;
    r.p[1] = key_lo.cast_mut().cast();
    unsafe { bl_op(5, &mut r, err) }
}
pub unsafe fn sift_r3_l0h_vis_xid_status_try(
    vis: *const CHrefVis,
    xid: u32,
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 1])
        .p(0, vis.cast_mut())
        .with_u32s([xid]);
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.i32s[2];
    }
    st
}
pub unsafe fn sift_r3_l0h_vis_pend_del_try(
    vis: *const CHrefVis,
    href: *const CL0HeapRef,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let r = SiftF2BlReq::default()
        .with_i32s([4, 2])
        .ptrs((vis.cast_mut(), href.cast_mut()));
    unsafe { bl_flag(r, &mut *(out), err) }
}
pub unsafe fn sift_r3_l0h_heap_fetch_try(
    heap: *const CHrefHeap,
    href: *const CL0HeapRef,
    out: *mut CHrefTuple,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r =
        crate::f2::storage::build::bl::bl_req(4, 3, heap.cast_mut().cast(), href.cast_mut().cast());
    r.p[2] = out.cast();
    unsafe { bl_flag(r, &mut *(ok_out), err) }
}
pub unsafe fn sift_r3_l0h_heap_hit_try(
    heap: *const CHrefHeap,
    href: *const CL0HeapRef,
    xmin: u32,
    cmin: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 4])
        .ptrs((heap.cast_mut(), href.cast_mut()))
        .with_u32s([xmin, cmin]);
    unsafe { bl_op(4, &mut r, err) }
}
use crate::f2::storage::build::hooks::sift_r3_host_read_next_fxid;
pub unsafe fn sift_r3_l0h_next_fxid() -> u64 {
    unsafe { sift_r3_host_read_next_fxid() }
}
pub fn sift_r3_l0h_xid_fxid_at(next: u64, xid: u32) -> u64 {
    if xid < 3 {
        return 2;
    }
    let next_xid = next as u32;
    let mut epoch = next >> 32;
    let precedes_or_eq = (xid.wrapping_sub(next_xid) as i32) <= 0;
    if precedes_or_eq {
        if xid > next_xid {
            epoch = epoch.wrapping_sub(1);
        }
    } else if xid < next_xid {
        epoch = epoch.wrapping_add(1);
    }
    (epoch << 32) | u64::from(xid)
}
pub unsafe fn sift_r3_l0h_io_alloc_try(
    io: *const CL0PageIO,
    out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = SiftF2BlReq::default().with_i32s([4, 6]).p(0, io.cast_mut());
        let st = bl_op(4, &mut r, err);
        if st == SiftStatus::Ok {
            *out = r.u32s[0];
        }
        st
    }
}
pub unsafe fn sift_r3_l0h_io_rec_begin_try(
    io: *const CL0PageIO,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([4, 8]).p(0, io.cast_mut());
    unsafe { bl_op(4, &mut r, err) }
}
pub unsafe fn sift_r3_l0h_io_rec_page_try(
    io: *const CL0PageIO,
    blk: u32,
    ptype: u16,
    full: bool,
    out: &mut *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::f2::storage::build::bl::bl_req(4, 9, io.cast_mut().cast(), ptr::null_mut());
    r.i32s[2] = i32::from(full);
    r.u32s[0] = blk;
    r.u32s[1] = u32::from(ptype);
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.p[1].cast();
    }
    st
}
pub unsafe fn sift_r3_l0h_io_rec_done_try(
    io: *const CL0PageIO,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 10])
        .p(0, io.cast_mut());
    unsafe { bl_op(4, &mut r, err) }
}
pub unsafe fn sift_r3_l0h_io_rdlock_try(
    io: *const CL0PageIO,
    blk: u32,
    ptype: u16,
    out: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 12])
        .with_u32s([blk, u32::from(ptype)])
        .p(0, io.cast_mut());
    let st = unsafe { bl_op(4, &mut r, err) };
    if st == SiftStatus::Ok {
        *out = r.p[1].cast();
    }
    st
}
pub unsafe fn sift_r3_l0h_io_rdunlock(io: *const CL0PageIO, blk: u32) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 4])
        .p(0, io.cast_mut())
        .with_u32s([blk]);
    unsafe { bl_fast(2, &mut r) };
}
#[derive(Debug)]
pub struct SiftR3L0hGcSubmitHrefTryArgs<'a0, 'a1> {
    pub gc: *mut c_void,
    pub ctx: *const c_void,
    pub loc: *const CRelFileLocator,
    pub part_id: u64,
    pub shard_id: u16,
    pub anchor: u32,
    pub refs: *const CL0HeapRef,
    pub bytes: u32,
    pub out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0h_gc_submit_href_try(
    SiftR3L0hGcSubmitHrefTryArgs {
        gc,
        ctx,
        loc,
        part_id,
        shard_id,
        anchor,
        refs,
        bytes,
        out,
        err,
    }: SiftR3L0hGcSubmitHrefTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let _ = err;
        #[repr(C)]
        struct GcReq {
            locator: CRelFileLocator,
            _p0: u32,
            part_id: u64,
            shard_id: u16,
            _p1: u16,
            expect_slab_blk: u32,
            expect_pd_blk: u32,
            _p2: u32,
            rec: *const c_void,
            rec_bytes: u32,
            _p3: [u32; 5],
        }
        let req = GcReq {
            locator: *loc,
            _p0: 0,
            part_id,
            shard_id,
            _p1: 0,
            expect_slab_blk: anchor,
            expect_pd_blk: INVALID_BLOCK_NUMBER,
            _p2: 0,
            rec: refs.cast(),
            rec_bytes: bytes,
            _p3: [0; 5],
        };
        unsafe extern "C" fn apply_cb(c: *mut c_void, items: *const *mut c_void, n: u32) {
            unsafe { pg_global::result(|| sift_r3_l0_shard_apply(c, items, n)) };
        }
        let rv = sift_l0_gc_submit(
            gc,
            (&raw const req).cast(),
            apply_cb as *const c_void,
            ctx.cast_mut(),
        );
        *out = rv;
        SiftStatus::Ok
    }
}
