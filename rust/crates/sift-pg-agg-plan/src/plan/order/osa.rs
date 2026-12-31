use crate::c::sift_host_log;
use crate::hooks::sift_cache_cx_bytes;
use crate::plan::node::ca;
use crate::plan::node::{FLOAT8OID, pg_free, pg_mcxt_create, rs_void};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::HostMemCtx;
use sift_col_am::osa::{ModeHost, ModeTable, OsaShipState, mode_canonical_f8, mode_type_countable};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftHugeBytes;
use sift_pg_agg_abi::externs::sift_r3_mcxt_delete;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned, SpillFile, SpillPos};

const F_MODE: u32 = 3984;
const OSA_RECORD_BYTES: usize = 64 * 1024;

/* ---- 7. OSA mode & ship (agg/osa/{mode,ship}.h) ---- */

#[derive(Copy, Clone, Debug)]
struct ModeMeta {
    cx: *mut HostMemCtx,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    order: *mut sift_abi::PgNode,
}

impl ModeMeta {
    #[inline]
    fn canonical(&self, v: u64) -> u64 {
        if self.typid == FLOAT8OID { mode_canonical_f8(v) } else { v }
    }
}

#[derive(Debug)]
pub struct RsAggMode {
    meta: ModeMeta,
    tbl: ModeTable,
}

struct ModeCtx<'a> {
    meta: ModeMeta,
    agen: *mut sift_abi::PgNode,
    ga: *mut sift_abi::PgNode,
    accs: &'a [*mut Acc],
}

impl ModeHost for ModeCtx<'_> {
    fn pair_hash(&mut self, sid: u32, value: u64) -> Result<u32, SiftError> {
        let m = &self.meta;
        Ok(ca::image_hash(m.typbyval, i32::from(m.typlen), m.canonical(value), sid)? as u32)
    }

    fn same_value(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        let m = &self.meta;
        Ok(ca::image_eq(m.typbyval, i32::from(m.typlen), m.canonical(a), m.canonical(b))? != 0)
    }

    fn copy_value(&mut self, value: u64) -> Result<u64, SiftError> {
        let m = &self.meta;
        // SAFETY: `m.cx` is the live child memory context created in `agg_mode_new`.
        unsafe { McxtRef::from_raw(m.cx) }.switch(|| crate::plan::node::direct::datum_copy(value, m.typbyval, m.typlen))
    }

    fn cx_mem_bytes(&mut self) -> Result<u64, SiftError> {
        // SAFETY: `self.meta.cx` is the live mode memory context.
        Ok(unsafe { sift_cache_cx_bytes(self.meta.cx) } as u64)
    }

    fn cmp_value(&mut self, a: u64, b: u64) -> Result<i32, SiftError> {
        ca::compare(self.meta.order, a, b)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        sift_pg_base::pg::check_interrupts()
    }

    fn spill_entry(&mut self, sid: u32, value: u64, count: i64) -> Result<(), SiftError> {
        ca::weighted(false, count, self.ga, value, sid)?;
        Ok(())
    }

    fn keep_result(&mut self, sid: u32, value: u64) -> Result<(), SiftError> {
        let acc = self.accs[sid as usize];
        ca::keep(self.agen, self.ga, acc.cast(), value)?;
        Ok(())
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
    if !mode_type_countable(typid, collid, dc.flag2, sortop, tc.oid2, tc.oid3) {
        return Ok(ptr::null_mut());
    }
    let mcx = pg_mcxt_create(0, cx, c"sift agg mode")?;
    let ss = ca::sort_support(cx.cast(), collid, sortop)?;
    let meta = ModeMeta { cx: mcx, typid, typlen: tc.index0 as i16, typbyval: tc.flag2, order: ss };
    let mode = RsAggMode { meta, tbl: ModeTable::new(mem_kb) };
    // SAFETY: `mcx` is a freshly created live child memory context of `cx`.
    let owned = unsafe { McxtRef::from_raw(mcx) }.own(mode)?;
    Ok(owned.as_opaque().cast())
}

pub unsafe fn mode_free_res(m: *mut RsAggMode) {
    if m.is_null() {
        return;
    }
    // SAFETY: `m` was returned by `agg_mode_new` (`PgOwned<RsAggMode>`); ownership ends here.
    unsafe {
        if let Ok(owned) = PgOwned::<RsAggMode>::from_opaque(m.cast())
            && let Some(mode) = owned.take()
        {
            let cx = mode.meta.cx;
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
            let mut ctx = ModeCtx { meta: m.meta, agen: ptr::null_mut(), ga, accs: &[] };
            m.tbl.spill(&mut ctx)?;
        }
        mode_free_res(raw.cast());
    }
    ca::gen_info(false, 2, ga, ptr::null_mut(), 0)?;
    Ok(())
}

pub unsafe fn mode_take_count_res(
    ga: *mut sift_abi::PgNode,
    sid: u32,
    value: usize,
    count: i64,
) -> Result<bool, SiftError> {
    let raw = ga_mode_info(ga.cast())?.arg1;
    // SAFETY: `raw` was returned by `agg_mode_new` (`PgOwned<RsAggMode>`).
    let kept = unsafe {
        let mut owned = PgOwned::<RsAggMode>::from_opaque(raw.cast())?;
        let m = owned.get().ok_or_else(|| SiftError::invariant("mode state already freed"))?;
        let mut ctx = ModeCtx { meta: m.meta, agen: ptr::null_mut(), ga, accs: &[] };
        m.tbl.count_pair(&mut ctx, sid, value as u64, count)?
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
        let mut ctx = ModeCtx { meta: m.meta, agen: agen.cast(), ga: ga.cast(), accs: opt_slice(accs, nsid as usize) };
        m.tbl.finish(&mut ctx, nsid)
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
struct RsOsaHeld {
    cx: *mut HostMemCtx,
    pairs: SpillFile,
    typlen: i16,
    typbyval: bool,
    rs: OsaShipState,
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
            if h.rs.note_pair_start(sid) {
                let pos = h.pairs.position()?;
                h.rs.set_pos(sid, pos.part, pos.at, None);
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
            let tc = ca::type_info(info.oid2, ptr::null_mut(), ptr::null_mut())?;
            let h = cx_ref
                .own(RsOsaHeld {
                    cx,
                    pairs,
                    typlen: tc.index0 as i16,
                    typbyval: tc.flag2,
                    rs: OsaShipState::new(nsid),
                })?
                .as_opaque();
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
        let (file, off, mut left) = h.rs.get_pos(sid);
        if left == 0 {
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
        h.rs.set_pos(sid, pos.part, pos.at, Some(left));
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
        let hdr = opt_slice(tail.cast::<u8>(), 4);
        let npairs = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let mut v1 = (*dst).v1 as u64;
        let mut nsid = info.oid5;
        if npairs > 0 && v1 == 0 {
            nsid = nsid.wrapping_add(1);
            v1 = u64::from(nsid);
        }
        let sid = v1.saturating_sub(1) as u32;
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
