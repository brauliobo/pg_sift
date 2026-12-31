use crate::plan::node::ca;
use crate::plan::node::{
    BITOID, CASHOID, VARBITOID, own_in_cx, owned_drop, pg_alloc_cx, pg_free, pg_mcxt_create, rs_out, rs_void,
};
use crate::plan::spill::iter::RsGroupSpillIter;
use crate::plan::spill::set::RsGroupSpill;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftGroupSpillIter;
use sift_host::SiftError;
use sift_ht::distinct::genkey::GenKeyTable;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_current as sift_r3_mcxt_current;
use sift_pg_agg_abi::externs::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
use sift_pg_agg_abi::vector::{CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::pg::borrow::PgRef;

/* ---- 2. SiftGenKey (offset 0 MUST stay `*mut GenKeyTable` for ht_generic direct exports) ---- */
#[repr(C)]
#[derive(Debug)]
pub(crate) struct RsGenKey {
    rs: *mut GenKeyTable,
    owned: *mut sift_abi::handles::SiftRsOwned,
    typid: u32,
    collid: u32,
    typlen: i16,
    typbyval: bool,
    by_image: bool,
    finfos: *mut sift_pg_sys::pg::FmgrInfo,
    finfo_sz: usize,
    cx: *mut HostMemCtx,
    vcx: *mut c_void,
}

impl RsGenKey {
    pub(crate) fn new(cx: PgRef<'_, HostMemCtx>, typid: u32, collid: u32) -> Result<*mut Self, SiftError> {
        let cx_p = cx.as_ptr();
        let probe = ca::type_info(typid, ptr::null_mut(), ptr::null_mut())?;
        let fsz = probe.value0 as usize;
        let finfos = pg_alloc_cx(cx_p, 3 * fsz, 8, true)?.cast::<sift_pg_sys::pg::FmgrInfo>();
        let tc = ca::type_info(typid, finfos.cast(), cx_p.cast())?;
        let k = pg_alloc_cx(cx_p, size_of::<Self>(), align_of::<Self>(), true)?.cast::<Self>();
        // SAFETY: `cx_p` is a live PostgreSQL memory context and `k` is freshly allocated in it.
        let (tbl, owned) = unsafe { sift_pg_base::pg::mcxt::pg_own_box(cx_p, GenKeyTable::new()) }?;
        let vcx = pg_mcxt_create(0, cx_p, c"sift generic key values")?;
        // SAFETY: `k` points to uninitialized space for one `RsGenKey`.
        unsafe {
            *k = Self {
                rs: tbl,
                owned,
                typid,
                collid,
                typlen: tc.index0 as i16,
                typbyval: tc.flag2,
                by_image: !tc.flag1,
                finfos,
                finfo_sz: fsz,
                cx: cx_p,
                vcx: vcx.cast(),
            };
        }
        Ok(k)
    }

    pub(crate) fn value_hash(&self, value: usize) -> Result<u32, SiftError> {
        if self.by_image && self.typbyval {
            // SAFETY: `self.typlen` bytes of `value` hold the by-value datum image.
            return Ok(unsafe { hash_bytes(opt_slice((&raw const value).cast::<u8>(), self.typlen as usize)) });
        }
        if self.by_image {
            let p = value as *const u8;
            // SAFETY: `value` is a detoasted varlena pointer.
            let b0 = unsafe { *p };
            let (data, len) = if (b0 & 0x01) != 0 {
                // SAFETY: 1-byte varlena header followed by `(b0 >> 1) - 1` payload bytes.
                (unsafe { p.add(1) }, usize::from(b0 >> 1) - 1)
            } else {
                // SAFETY: 4-byte varlena header followed by `(hdr >> 2) - 4` payload bytes.
                let hdr = unsafe { ptr::read_unaligned(p.cast::<u32>()) };
                (unsafe { p.add(4) }, ((hdr >> 2) as usize) - 4)
            };
            // SAFETY: `data` holds `len` varlena payload bytes.
            return Ok(unsafe { hash_bytes(opt_slice(data, len)) });
        }
        crate::plan::node::direct::fn_call1_coll(self.finfos.cast(), self.collid, value as u64)
    }

    pub(crate) fn equal(&self, a_val: usize, b_val: usize) -> Result<bool, SiftError> {
        // SAFETY: `self.finfos` has 3 `FmgrInfo` slots of size `self.finfo_sz`; slot 1 is the equality function.
        let eq_finfo = unsafe { self.finfos.byte_add(self.finfo_sz) };
        crate::plan::node::direct::fn_call2_coll(eq_finfo.cast(), self.collid, a_val as u64, b_val as u64)
    }

    fn find_slot(&self, value: usize, hash: u32) -> Result<(u32, u32), SiftError> {
        // SAFETY: `self.rs` is the live `GenKeyTable` owned by `self.owned`.
        let tbl = unsafe { &*self.rs };
        let mut at = tbl.probe_start(hash);
        loop {
            let Some((code, cand)) = tbl.probe_next(hash, &mut at) else {
                return Ok((0, at));
            };
            if self.equal(cand, value)? {
                return Ok((code, at));
            }
        }
    }

    pub(crate) fn find(&self, value: usize) -> Result<u32, SiftError> {
        let h = self.value_hash(value)?;
        Ok(self.find_slot(value, h)?.0)
    }

    pub(crate) fn intern(&mut self, value: usize) -> Result<u32, SiftError> {
        let hash = self.value_hash(value)?;
        let (found, at) = self.find_slot(value, hash)?;
        if found != 0 {
            return Ok(found);
        }
        // SAFETY: `self.vcx` is the live value memory context owned by `self`.
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.vcx.cast::<HostMemCtx>()) };
        let cpres = crate::plan::node::direct::datum_copy(value as u64, self.typbyval, self.typlen);
        drop(_old_mcxt);
        let copied = cpres? as usize;
        let val_bytes = if self.typbyval {
            0
        } else {
            crate::plan::node::direct::datum_size(copied as u64, self.typbyval, self.typlen)?
        };
        // SAFETY: `self.rs` is exclusively accessed through `&mut self`.
        let Some(code) = unsafe { &mut *self.rs }.insert(at, hash, copied, val_bytes) else {
            return Err(SiftError::limit(
                "an aggregate key column has more distinct values than one interner holds",
                "Group by fewer keys, or run the statement with sift.enable_agg = off.",
            ));
        };
        Ok(code)
    }

    pub(crate) fn reset(&mut self) {
        // SAFETY: `self.vcx` and `self.rs` are live and owned by `self`.
        unsafe {
            sift_r3_mcxt_reset(self.vcx.cast::<HostMemCtx>());
            (&mut *self.rs).reset();
        }
    }

    pub(crate) unsafe fn free_raw(k_ptr: *mut Self) {
        if k_ptr.is_null() {
            return;
        }
        // SAFETY: caller transfers ownership of `k_ptr` allocated in `RsGenKey::new`.
        let (vcx, owned, finfos) = unsafe {
            let k = &*k_ptr;
            (k.vcx, k.owned, k.finfos)
        };
        // SAFETY: `vcx` and `owned` belong exclusively to `k_ptr`.
        unsafe {
            sift_r3_mcxt_delete(vcx.cast::<HostMemCtx>());
            sift_pg_base::pg::externs::sift_rs_owned_drop(owned);
        }
        pg_free(finfos.cast());
        pg_free(k_ptr.cast());
    }
}

pub fn sift_genkey_supported(typid: u32) -> bool {
    rs_out(|| genkey_supported(typid))
}
pub(crate) fn genkey_supported(typid: u32) -> Result<bool, SiftError> {
    let tc = ca::type_info(typid, ptr::null_mut(), ptr::null_mut())?;
    Ok(tc.flag0 && (tc.flag1 || matches!(typid, CASHOID | BITOID | VARBITOID)))
}

struct RecordSink<F> {
    put: F,
    result: Result<(), SiftError>,
}

unsafe extern "C" fn put_record<F: FnMut(u64, &[u8]) -> Result<(), SiftError>>(
    arg: *mut c_void,
    hash: u64,
    rec: *const u8,
    len: u32,
) {
    // SAFETY: rec_flush_ht passes this sink for the synchronous callback and a live record of len bytes.
    let (sink, bytes) = unsafe { (&mut *arg.cast::<RecordSink<F>>(), opt_slice(rec, len as usize)) };
    if sink.result.is_ok() {
        sink.result = (sink.put)(hash, bytes);
    }
}

pub fn rec_flush_ht<F: FnMut(u64, &[u8]) -> Result<(), SiftError>>(
    ht: &CSiftSaltedHT,
    shape: &CSiftRadixShape,
    buf: &mut CSiftRecBuf,
    put: F,
) -> Result<(), SiftError> {
    let mut sink = RecordSink { put, result: Ok(()) };
    crate::plan::node::direct::rec_flush_ht(
        ptr::from_ref(ht).cast_mut().cast(),
        ptr::from_ref(shape).cast_mut().cast(),
        ptr::from_mut(buf).cast(),
        put_record::<F> as *mut _,
        ptr::from_mut(&mut sink).cast(),
    )?;
    sink.result
}
pub fn rec_table_init(ht: &mut CSiftSaltedHT, slots: u32, shape: &CSiftRadixShape) -> Result<(), SiftError> {
    crate::plan::node::direct::ht_init_radix(
        (ht as *mut CSiftSaltedHT).cast(),
        (shape as *const CSiftRadixShape).cast_mut().cast(),
        slots,
    )
}
pub fn rec_merge(m: &mut CSiftRecMerge, rec: &[u8]) -> Result<(), SiftError> {
    crate::plan::node::direct::rec_merge((m as *mut CSiftRecMerge).cast(), rec.as_ptr().cast_mut().cast())
}
pub fn rec_merge_state(m: &mut CSiftRecMerge, rec: &[u8]) -> Result<*mut CSiftAggSlot64, SiftError> {
    Ok(crate::plan::node::direct::rec_merge_state((m as *mut CSiftRecMerge).cast(), rec.as_ptr().cast_mut().cast())?
        .cast())
}
pub fn rec_distinct_count(m: &mut CSiftRecMerge, slot: &mut CSiftAggSlot64, count: u64) -> Result<(), SiftError> {
    crate::plan::node::direct::rec_distinct_count(
        (m as *mut CSiftRecMerge).cast(),
        (slot as *mut CSiftAggSlot64).cast(),
        count,
    )
}
pub fn shape_part_begin(sh: &CSiftRadixShape) -> Result<(), SiftError> {
    crate::plan::node::direct::radix_part_begin((sh as *const CSiftRadixShape).cast_mut().cast())
}
pub fn shape_held(sh: &CSiftRadixShape) -> Result<u64, SiftError> {
    crate::plan::node::direct::radix_held((sh as *const CSiftRadixShape).cast_mut().cast())
}
pub fn spill_phase_visit(is_read: bool) {
    let _ = ca::phase(if is_read { 1 } else { 2 });
}

/* ---- 4. SiftGroupSpill public C-ABI entrypoints ---- */
/// The child context created for one spill and deleted after its registered owner is released.
#[derive(Debug)]
pub(super) struct SpillContext(*mut HostMemCtx);

impl SpillContext {
    pub(super) fn as_ptr(&self) -> *mut HostMemCtx {
        self.0
    }
}

/// A single cleanup registered by own_in_cx, consumed on early release.
#[derive(Debug)]
pub(super) struct Registration(*mut crate::plan::node::OwnedSlot);

unsafe extern "C" fn drop_gspill_cb(p: *mut c_void) {
    // SAFETY: registered via `own_in_cx` with `Box::into_raw(RsGroupSpill)`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsGroupSpill>()) };
}
unsafe extern "C" fn drop_gspill_iter_cb(p: *mut c_void) {
    // SAFETY: registered via `own_in_cx` with `Box::into_raw(RsGroupSpillIter)`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsGroupSpillIter<'_>>()) };
}
pub unsafe extern "C" fn sift_gspill_new(
    shape: *const CSiftRadixShape,
    buffer_budget: u64,
) -> *mut sift_abi::handles::SiftGroupSpill {
    // SAFETY: `shape` stays valid for the lifetime of the returned `SiftGroupSpill`.
    unsafe {
        rs_out(|| {
            let cur = sift_r3_mcxt_current();
            let cxt = pg_mcxt_create(3, cur, c"group spill")?;
            let sp = Box::into_raw(RsGroupSpill::new(*shape, SpillContext(cxt), buffer_budget));
            let slot = own_in_cx(cxt, sp.cast(), drop_gspill_cb)?;
            (*sp).owner = Some(Registration(slot));
            Ok(sp)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_gspill_put_ht(sp: *mut sift_abi::handles::SiftGroupSpill, ht: *const CSiftSaltedHT) {
    // SAFETY: caller passes live `sp` and `ht` pointers.
    unsafe {
        rs_void(|| {
            let s = &mut *sp.cast::<RsGroupSpill>();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.cxt.as_ptr());
            let res = s.put_ht(&*ht);
            drop(_old_mcxt);
            res
        });
    }
}
pub unsafe fn sift_gspill_put_bucket_ht(
    sp: *mut sift_abi::handles::SiftGroupSpill,
    bucket: u32,
    ht: *const CSiftSaltedHT,
) {
    // SAFETY: caller passes live `sp` and `ht` pointers.
    unsafe {
        rs_void(|| {
            let s = &mut *sp.cast::<RsGroupSpill>();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.cxt.as_ptr());
            let res = s.put_bucket_ht(bucket, &*ht);
            drop(_old_mcxt);
            res
        });
    }
}
pub unsafe fn sift_gspill_flush(sp: *mut sift_abi::handles::SiftGroupSpill) {
    // SAFETY: caller passes a live `sp` pointer.
    unsafe {
        rs_void(|| {
            let s = &mut *sp.cast::<RsGroupSpill>();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.cxt.as_ptr());
            let res = s.flush();
            drop(_old_mcxt);
            res
        });
    }
}
pub fn gspill_iter_begin_res(
    sp: &mut RsGroupSpill,
    budget: u64,
    consume: bool,
) -> Result<*mut RsGroupSpillIter<'_>, SiftError> {
    let cxt = sp.cxt.as_ptr();
    // SAFETY: `cxt` is the live spill memory context owned by `sp`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cxt) };
    let it = Box::into_raw(RsGroupSpillIter::begin(sp, budget, consume)?);
    let slot = own_in_cx(cxt, it.cast(), drop_gspill_iter_cb)?;
    // SAFETY: the new iterator has not been published yet.
    unsafe { (*it).owner = Some(Registration(slot)) };
    Ok(it)
}
pub unsafe extern "C" fn sift_gspill_iter_begin(
    sp: *mut sift_abi::handles::SiftGroupSpill,
    budget: u64,
    consume: bool,
) -> *mut SiftGroupSpillIter {
    // SAFETY: caller passes a live `SiftGroupSpill` pointer.
    rs_out(|| gspill_iter_begin_res(unsafe { &mut *sp.cast::<RsGroupSpill>() }, budget, consume)).cast()
}
pub fn gspill_iter_next_res(it: &mut RsGroupSpillIter<'_>) -> Result<*const CSiftSaltedHT, SiftError> {
    // SAFETY: `it.sp.cxt.as_ptr()` is the live spill memory context.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(it.sp.cxt.as_ptr()) };
    let res = it.next_ht();
    drop(_old_mcxt);
    res
}
pub unsafe extern "C" fn sift_gspill_iter_next(it: *mut SiftGroupSpillIter) -> *const CSiftSaltedHT {
    // SAFETY: caller passes a live `SiftGroupSpillIter` pointer.
    rs_out(|| gspill_iter_next_res(unsafe { &mut *it.cast::<RsGroupSpillIter<'_>>() }))
}
pub unsafe fn gspill_iter_end_res(it: *mut RsGroupSpillIter<'_>) {
    // SAFETY: caller transfers ownership of `it` created by `gspill_iter_begin_res`.
    unsafe {
        (*it).close();
        owned_drop((*it).owner.take().map_or(ptr::null_mut(), |slot| slot.0));
    }
}
pub unsafe extern "C" fn sift_gspill_iter_end(it: *mut SiftGroupSpillIter) {
    // SAFETY: caller transfers ownership of `it`.
    unsafe { gspill_iter_end_res(it.cast()) };
}
pub unsafe fn gspill_free_res(sp: *mut RsGroupSpill) {
    // SAFETY: caller transfers ownership of `sp` created by `sift_gspill_new`.
    unsafe {
        let s = &mut *sp;
        let cxt = s.cxt.as_ptr();
        s.close();
        if let Some(slot) = s.owner.take() {
            owned_drop(slot.0);
        }
        sift_r3_mcxt_delete(cxt);
    }
}
pub unsafe extern "C" fn sift_gspill_free(sp: *mut sift_abi::handles::SiftGroupSpill) {
    // SAFETY: caller transfers ownership of `sp`.
    unsafe { gspill_free_res(sp.cast()) };
}
pub unsafe fn sift_genkey_new(cx: *mut HostMemCtx, typid: u32, collid: u32) -> *mut sift_abi::PgNode {
    rs_out(|| {
        // SAFETY: caller passes a live PostgreSQL `MemoryContext`.
        let cx_r = unsafe { PgRef::from_raw(cx) }.ok_or_else(|| SiftError::invalid("sift: null genkey context"))?;
        Ok(RsGenKey::new(cx_r, typid, collid)?.cast())
    })
}
pub unsafe fn sift_genkey_intern(k: *mut sift_abi::PgNode, value: usize) -> u32 {
    // SAFETY: caller passes a live `RsGenKey` pointer.
    rs_out(|| unsafe { &mut *k.cast::<RsGenKey>() }.intern(value))
}
pub unsafe fn sift_genkey_free(k: *mut sift_abi::PgNode) {
    // SAFETY: caller transfers ownership of `k`.
    unsafe { RsGenKey::free_raw(k.cast()) };
}
