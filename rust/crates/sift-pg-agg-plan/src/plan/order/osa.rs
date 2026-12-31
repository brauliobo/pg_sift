use crate::c::sift_host_log;
use crate::hooks::{
    osa_mode_canonical_f8, osa_mode_count_run, osa_mode_countable, osa_mode_drop_inner, osa_mode_finish_run,
    osa_mode_new_inner, osa_mode_spill_run, osa_ship_drop_inner, osa_ship_new_inner, osa_ship_note_pair_inner,
    osa_ship_pos_get_inner, osa_ship_pos_set_inner, osa_ship_take_hdr_inner, sift_cache_cx_bytes,
};
use crate::plan::node::ca;
use crate::plan::node::{FLOAT8OID, pg_free, pg_mcxt_create, rs_void};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftHugeBytes;
use sift_pg_agg_abi::externs::sift_r3_mcxt_delete;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned, SpillFile, SpillPos};
use sift_pg_core::sys::crt::osa_order::{
    OSA_MODE_CMP, OSA_MODE_COPY, OSA_MODE_EQ, OSA_MODE_HASH, OSA_MODE_INTR, OSA_MODE_KEEP, OSA_MODE_MEM, OSA_MODE_SPILL,
};

const F_MODE: u32 = 3984;
const OSA_RECORD_BYTES: usize = 64 * 1024;

/* ---- 7. OSA mode & ship (agg/osa/{mode,ship}.h) ---- */

#[derive(Debug)]
struct ModeTbl(*mut sift_abi::PgNode);

impl Drop for ModeTbl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `osa_mode_new_inner` and is uniquely owned here.
            unsafe { osa_mode_drop_inner(self.0.cast()) };
        }
    }
}

#[derive(Debug)]
pub struct RsAggMode {
    cx: *mut HostMemCtx,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    order: *mut sift_abi::PgNode,
    tbl: ModeTbl,
}

struct ModeCbCtx<'a> {
    m: &'a RsAggMode,
    agen: *mut sift_abi::PgNode,
    ga: *mut sift_abi::PgNode,
    accs: &'a [*mut Acc],
}

#[inline]
fn mode_canonical(m: &RsAggMode, v: usize) -> usize {
    if m.typid != FLOAT8OID {
        return v;
    }
    osa_mode_canonical_f8(v as u64) as usize
}

unsafe extern "C" fn mode_cb(
    arg: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `osa_mode_*_run` passes `&ModeCbCtx` live for the call and writable `out`/`err`.
    unsafe {
        crate::guard::run_ffi(err, || {
            let ctx = &*arg.cast::<ModeCbCtx<'_>>();
            let (m, mut res) = (ctx.m, 0u64);
            match op {
                OSA_MODE_HASH => {
                    res = ca::image_hash(
                        m.typbyval,
                        i32::from(m.typlen),
                        mode_canonical(m, b as usize) as u64,
                        a as u32,
                    )?;
                }
                OSA_MODE_EQ => {
                    res = ca::image_eq(
                        m.typbyval,
                        i32::from(m.typlen),
                        mode_canonical(m, a as usize) as u64,
                        mode_canonical(m, b as usize) as u64,
                    )?;
                }
                OSA_MODE_COPY => {
                    res = McxtRef::from_raw(m.cx)
                        .switch(|| crate::plan::node::direct::datum_copy(a, m.typbyval, m.typlen))?;
                }
                OSA_MODE_MEM => {
                    res = sift_cache_cx_bytes(m.cx) as u64;
                }
                OSA_MODE_CMP => {
                    res = i64::from(ca::compare(m.order, a, b)?) as u64;
                }
                OSA_MODE_INTR => {
                    sift_pg_base::pg::check_interrupts()?;
                }
                OSA_MODE_SPILL => {
                    ca::weighted(false, c, ctx.ga, b, a as u32)?;
                }
                OSA_MODE_KEEP => {
                    let acc = ctx.accs[a as usize];
                    ca::keep(ctx.agen, ctx.ga, acc.cast(), b)?;
                }
                _ => {}
            }
            *out = res;
            Ok(())
        })
    }
}

fn ga_mode_info(ga: *mut sift_abi::handles::AggGenAgg) -> Result<ca::GenInfo, SiftError> {
    ca::gen_info(false, 1, ga.cast(), ptr::null_mut(), 0)
}

pub unsafe fn agg_mode_new(
    ga: *mut sift_abi::handles::AggGenAgg,
    cx: *mut HostMemCtx,
    mem_kb: c_int,
) -> Result<*mut RsAggMode, SiftError> {
    let info = ga_mode_info(ga)?;
    if info.oid1 != F_MODE || info.index1 != 1 || !info.flag0 {
        return Ok(ptr::null_mut());
    }
    let (typid, collid, sortop) = (info.oid2, info.oid3, info.oid4);
    let tc = ca::type_info(typid, ptr::null_mut(), ptr::null_mut())?;
    let dc = ca::column_op(1, 0, 0, collid, 0, 0)?;
    if !osa_mode_countable(typid, collid, dc.flag2, sortop, tc.oid2, tc.oid3) {
        return Ok(ptr::null_mut());
    }
    let mcx = pg_mcxt_create(0, cx, c"sift agg mode")?;
    let ss = ca::sort_support(cx.cast(), collid, sortop)?;
    let tbl = ModeTbl(osa_mode_new_inner(mem_kb).cast());
    let mode = RsAggMode { cx: mcx, typid, typlen: tc.index0 as i16, typbyval: tc.flag2, order: ss, tbl };
    // SAFETY: `mcx` is a freshly created live child memory context of `cx`.
    let owned = unsafe { McxtRef::from_raw(mcx) }.own(mode)?;
    Ok(owned.as_opaque().cast())
}

pub fn mode_free_res(m: *mut RsAggMode) {
    if m.is_null() {
        return;
    }
    // SAFETY: `m` was returned by `agg_mode_new` (`PgOwned<RsAggMode>`); ownership ends here.
    unsafe {
        if let Ok(owned) = PgOwned::<RsAggMode>::from_opaque(m.cast())
            && let Some(mode) = owned.take()
        {
            let cx = mode.cx;
            drop(mode);
            sift_r3_mcxt_delete(cx);
        }
    }
}

unsafe fn mode_spill_res(ga: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let raw = ga_mode_info(ga.cast())?.arg1;
    // SAFETY: `raw` was returned by `agg_mode_new` (`PgOwned<RsAggMode>`).
    unsafe {
        {
            let mut owned = PgOwned::<RsAggMode>::from_opaque(raw.cast())?;
            let m = owned.get().ok_or_else(|| SiftError::invariant("mode state already freed"))?;
            let mut ctx = ModeCbCtx { m, agen: ptr::null_mut(), ga, accs: &[] };
            osa_mode_spill_run(m.tbl.0.cast(), (&raw mut ctx).cast(), mode_cb)?;
        }
        mode_free_res(raw.cast());
    }
    ca::gen_info(false, 2, ga, ptr::null_mut(), 0)?;
    Ok(())
}

pub fn mode_take_count_res(ga: *mut sift_abi::PgNode, sid: u32, value: usize, count: i64) -> Result<bool, SiftError> {
    let raw = ga_mode_info(ga.cast())?.arg1;
    // SAFETY: `raw` was returned by `agg_mode_new` (`PgOwned<RsAggMode>`).
    let kept = unsafe {
        let mut owned = PgOwned::<RsAggMode>::from_opaque(raw.cast())?;
        let m = owned.get().ok_or_else(|| SiftError::invariant("mode state already freed"))?;
        let mut ctx = ModeCbCtx { m, agen: ptr::null_mut(), ga, accs: &[] };
        let mut kept = false;
        osa_mode_count_run(m.tbl.0.cast(), (&raw mut ctx).cast(), mode_cb, sid, value as u64, count, &mut kept)?;
        kept
    };
    if kept {
        return Ok(true);
    }
    let msg = b"sift: mode() moved to a tuplesort";
    // SAFETY: `msg` is a static UTF-8 slice valid for `msg.len()` bytes.
    unsafe { sift_host_log(0, msg.as_ptr(), msg.len()) };
    // SAFETY: `ga` holds a live `RsAggMode` handle.
    unsafe { mode_spill_res(ga)? };
    Ok(false)
}

pub unsafe fn agg_mode_finish(
    agen: *mut sift_abi::handles::AggGen,
    ga: *mut sift_abi::handles::AggGenAgg,
    accs: *mut *mut Acc,
    nsid: u32,
) -> Result<(), SiftError> {
    let info = ga_mode_info(ga)?;
    // SAFETY: `info.arg1` is a live `PgOwned<RsAggMode>` and `accs` has `nsid` entries.
    unsafe {
        let mut owned = PgOwned::<RsAggMode>::from_opaque(info.arg1.cast())?;
        let m = owned.get().ok_or_else(|| SiftError::invariant("mode state already freed"))?;
        let mut ctx = ModeCbCtx { m, agen: agen.cast(), ga: ga.cast(), accs: opt_slice(accs, nsid as usize) };
        osa_mode_finish_run(m.tbl.0.cast(), (&raw mut ctx).cast(), mode_cb, nsid)
    }
}

/* ---- OSA ship ---- */
/// What stands before a value in the file of the pairs: how often it occurs, and its length.
#[derive(Clone, Copy, Default)]
struct PairHead {
    count: i64,
    len: u32,
}
sift_abi::record!(PairHead { count: i64, len: u32 });

#[derive(Debug)]
struct ShipState(*mut sift_abi::PgNode);

impl Drop for ShipState {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `osa_ship_new_inner` and is uniquely owned here.
            unsafe { osa_ship_drop_inner(self.0.cast()) };
        }
    }
}

#[derive(Debug)]
struct RsOsaHeld {
    cx: *mut HostMemCtx,
    pairs: SpillFile,
    typlen: i16,
    typbyval: bool,
    rs: ShipState,
}

pub(crate) fn osa_shippable(a: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(ca::eval(false, a, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 4)?.0)
}

pub unsafe extern "C" fn sift_ca_osa_hold_pair(arg: *mut c_void, sid: u32, value: usize, count: i64) {
    // SAFETY: `agg_osa_hold` registered `PgOwned<RsOsaHeld>` as `arg`.
    unsafe {
        rs_void(|| {
            let mut owned = PgOwned::<RsOsaHeld>::from_opaque(arg)?;
            let h = owned.get().ok_or_else(|| SiftError::invariant("osa held state already released"))?;
            let mut need_tell = false;
            osa_ship_note_pair_inner(h.rs.0.cast(), sid, &mut need_tell);
            if need_tell {
                let pos = h.pairs.position()?;
                osa_ship_pos_set_inner(h.rs.0.cast(), sid, pos.part, pos.at, 0, false);
            }
            let (buf_p, _, len) = ca::serialize(h.typbyval, ptr::null_mut(), i32::from(h.typlen), value as u64, 2)?;
            let buf = buf_p.cast::<u8>();
            let write_res: Result<(), SiftError> = (|| {
                h.pairs.write_all(&[PairHead { count, len: len as u32 }])?;
                h.pairs.write(opt_slice(buf, len as usize))
            })();
            pg_free(buf.cast());
            write_res
        });
    }
}

pub(crate) unsafe fn osa_hold_impl(
    agen: *mut sift_abi::handles::AggGen,
    ga: *mut sift_abi::handles::AggGenAgg,
) -> Result<(), SiftError> {
    // SAFETY: caller provides live `agen` and `ga` handles.
    unsafe {
        let info = ga_mode_info(ga.cast())?;
        let nsid = info.oid5;
        if nsid == 0 {
            return Ok(());
        }
        let ginfo = ca::gen_info(true, 0, agen.cast(), ptr::null_mut(), 0)?;
        let cx = pg_mcxt_create(0, ginfo.arg1.cast(), c"sift agg ordered-set inputs held")?;
        let cx_ref = McxtRef::from_raw(cx);
        cx_ref.switch(|| -> Result<(), SiftError> {
            let pairs = SpillFile::for_query()?;
            let rs = ShipState(osa_ship_new_inner(nsid).cast());
            let tc = ca::type_info(info.oid2, ptr::null_mut(), ptr::null_mut())?;
            let h = cx_ref.own(RsOsaHeld { cx, pairs, typlen: tc.index0 as i16, typbyval: tc.flag2, rs })?.as_opaque();
            crate::plan::node::snapshot::hold_pairs(ga.cast(), h.cast())?;
            if !info.arg1.is_null() {
                mode_spill_res(ga.cast())?;
            }
            ca::each_acc(ga.cast(), h.cast())
        })
    }
}

pub unsafe extern "C" fn agg_osa_hold(agen: *mut sift_abi::handles::AggGen, ga: *mut sift_abi::handles::AggGenAgg) {
    rs_void(|| unsafe { osa_hold_impl(agen, ga) });
}

pub unsafe fn agg_osa_put(
    ga: *mut sift_abi::handles::AggGenAgg,
    sid: u32,
    out: *mut Acc,
    buf: *mut CSiftHugeBytes,
) -> Result<bool, SiftError> {
    // SAFETY: `ga` holds a live `PgOwned<RsOsaHeld>`; `out` and `buf` are valid writable pointers.
    unsafe {
        let info = ga_mode_info(ga)?;
        let mut owned = PgOwned::<RsOsaHeld>::from_opaque(info.arg2.cast())?;
        let h = owned.get().ok_or_else(|| SiftError::invariant("osa held state already released"))?;
        let header = (*buf).len;
        let (mut file, mut off, mut left) = (0i32, 0i64, 0u64);
        if !osa_ship_pos_get_inner(h.rs.0.cast(), sid, &mut file, &mut off, &mut left) {
            (*out).v1 = 0;
            return Ok(false);
        }
        h.pairs.seek(SpillPos { part: file, at: off })?;
        let mut npairs = 0u32;
        crate::plan::node::direct::hbytes_put_raw(buf.cast(), npairs.to_ne_bytes().as_ptr().cast(), 4)?;
        loop {
            sift_pg_base::pg::check_interrupts()?;
            let PairHead { count, len } = h.pairs.read_one()?;
            for (ptr_v, sz) in [((&raw const count).cast::<u8>(), 8u32), ((&raw const len).cast(), 4u32)] {
                crate::plan::node::hbytes_put(buf.cast(), ptr_v.cast(), sz)?;
            }
            let room = crate::plan::node::direct::hbytes_room_raw(buf.cast(), u64::from(len))?;
            sift_pg_base::zero::zero_slice(room.cast::<u8>(), len as usize);
            h.pairs.read(sift_pg_base::guard::opt_slice_mut(room.cast::<u8>(), len as usize))?;
            (&mut *buf).len += len as usize;
            npairs += 1;
            left -= 1;
            if left == 0 || ((*buf).len - header) >= OSA_RECORD_BYTES {
                break;
            }
        }
        let pos = h.pairs.position()?;
        osa_ship_pos_set_inner(h.rs.0.cast(), sid, pos.part, pos.at, left, true);
        let dst = (*buf).buf.add(header);
        sift_pg_base::guard::copy_opt(npairs.to_ne_bytes().as_ptr(), dst, 4);
        (*out).v1 = 1;
        Ok(left > 0)
    }
}

pub unsafe fn agg_osa_take(
    agen: *mut sift_abi::handles::AggGen,
    ga: *mut sift_abi::handles::AggGenAgg,
    dst: *mut Acc,
    mut tail: *const c_char,
) -> Result<*const c_char, SiftError> {
    // SAFETY: caller provides live `agen`, `ga`, `dst`, and serialized byte buffer `tail`.
    unsafe {
        let info = ga_mode_info(ga)?;
        let ginfo = ca::gen_info(true, 0, agen.cast(), ptr::null_mut(), 0)?;
        let (tmp_ec, tmp_ptm) = (ginfo.arg2, ginfo.arg3);
        let mut v1 = (*dst).v1 as u64;
        let (mut nsid, mut sid) = (info.oid5, 0u32);
        let npairs = osa_ship_take_hdr_inner(opt_slice(tail.cast::<u8>(), 4), &mut v1, &mut nsid, &mut sid);
        (*dst).v1 = v1 as i64;
        ca::gen_info(false, 4, ga.cast(), ptr::null_mut(), nsid)?;
        tail = tail.add(4);
        for _ in 0..npairs {
            sift_pg_base::pg::check_interrupts()?;
            let step = McxtRef::from_raw(tmp_ptm.cast::<HostMemCtx>()).switch(|| -> Result<(), SiftError> {
                let hdr = opt_slice(tail.cast::<u8>(), 12);
                let count = i64::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3], hdr[4], hdr[5], hdr[6], hdr[7]]);
                let len = u32::from_ne_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
                let (_, val_u64, _) = ca::serialize(false, tail.add(12) as *mut sift_abi::PgNode, 0, 0, 1)?;
                let value = val_u64 as usize;
                (*dst).aux += count;
                let cur_mode = ga_mode_info(ga)?.arg1;
                let taken =
                    if !cur_mode.is_null() { mode_take_count_res(ga.cast(), sid, value, count)? } else { false };
                if !taken {
                    ca::weighted(false, count, ga.cast(), value as u64, sid)?;
                }
                tail = tail.add(12 + (len as usize));
                Ok(())
            });
            crate::plan::node::reset_expr(tmp_ec)?;
            step?;
        }
        Ok(tail)
    }
}

pub(crate) unsafe fn osa_release_impl(ga: *mut sift_abi::handles::AggGenAgg) -> Result<(), SiftError> {
    // SAFETY: `ga` holds an optional `PgOwned<RsOsaHeld>` from `osa_hold_impl`.
    unsafe {
        let info = ga_mode_info(ga.cast())?;
        if info.arg2.is_null() {
            return Ok(());
        }
        if let Ok(owned) = PgOwned::<RsOsaHeld>::from_opaque(info.arg2.cast())
            && let Some(h) = owned.take()
        {
            let cx = h.cx;
            drop(h);
            sift_r3_mcxt_delete(cx);
        }
        ca::gen_info(false, 3, ga.cast(), ptr::null_mut(), 0)?;
        Ok(())
    }
}

pub unsafe extern "C" fn agg_osa_release(ga: *mut sift_abi::handles::AggGenAgg) {
    rs_void(|| unsafe { osa_release_impl(ga) });
}
