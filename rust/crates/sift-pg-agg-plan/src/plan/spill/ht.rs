use crate::pg::NodeOpt;
use crate::plan::node::{
    BITOID, CASHOID, VARBITOID, ca, own_in_cx, owned_drop, pg_alloc_cx, pg_free, pg_mcxt_create, rs_out, rs_void,
};
use crate::plan::spill::iter::RsGroupSpillIter;
use crate::plan::spill::set::RsGroupSpill;
use core::ffi::c_void;
use core::ptr::{self, NonNull};
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftGroupSpillIter;
use sift_host::SiftError;
use sift_ht::distinct::genkey::GenKeyTable;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_current as sift_r3_mcxt_current;
use sift_pg_agg_abi::externs::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
use sift_pg_agg_abi::vector::{CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

type Functions = [sift_pg_sys::pg::FmgrInfo; 3];
// The direct hash table exports read the table pointer at offset zero.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct RsGenKey<'a> {
    rs: NonNull<GenKeyTable>,
    owned: NonNull<sift_abi::handles::SiftRsOwned>,
    typid: u32,
    collid: u32,
    typlen: i16,
    typbyval: bool,
    by_image: bool,
    finfos: PgRef<'a, Functions>,
    vcx: PgRef<'a, HostMemCtx>,
}

impl<'a> RsGenKey<'a> {
    pub(crate) fn new(cx: PgRef<'a, HostMemCtx>, typid: u32, collid: u32) -> Result<*mut Self, SiftError> {
        let cx_p = cx.as_ptr();
        let finfos = pg_alloc_cx(cx_p, size_of::<Functions>(), align_of::<Functions>(), true)?.cast::<Functions>();
        let tc = ca::type_info(typid, Some(unsafe { (&mut *finfos, &*cx_p) }))?;
        let k = pg_alloc_cx(cx_p, size_of::<Self>(), align_of::<Self>(), true)?.cast::<Self>();
        // SAFETY: `cx_p` is a live PostgreSQL memory context and `k` is freshly allocated in it.
        let (tbl, owned) = unsafe { sift_pg_base::pg::mcxt::pg_own_box(cx_p, GenKeyTable::new()) }?;
        let vcx = pg_mcxt_create(0, cx_p, c"sift generic key values")?;
        // SAFETY: `k` points to uninitialized space for one `RsGenKey`.
        unsafe {
            k.write(Self {
                rs: NonNull::new(tbl).ok_or_else(|| SiftError::invariant("missing generic key table"))?,
                owned: NonNull::new(owned).ok_or_else(|| SiftError::invariant("missing generic key owner"))?,
                typid,
                collid,
                typlen: tc.index0 as i16,
                typbyval: tc.flag2,
                by_image: !tc.flag1,
                finfos: PgRef::from_raw(finfos).ok_or_else(|| SiftError::invariant("missing key functions"))?,
                vcx: PgRef::from_raw(vcx).ok_or_else(|| SiftError::invariant("missing key values context"))?,
            });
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
        crate::plan::node::direct::fn_call1_coll(self.finfos.as_ptr().cast(), self.collid, value as u64)
    }

    pub(crate) fn equal(&self, a_val: usize, b_val: usize) -> Result<bool, SiftError> {
        // SAFETY: `self.finfos` has 3 `FmgrInfo` slots; slot 1 is the equality function.
        let eq_finfo = self.finfos.as_ptr().cast::<sift_pg_sys::pg::FmgrInfo>().wrapping_add(1);
        crate::plan::node::direct::fn_call2_coll(eq_finfo.cast(), self.collid, a_val as u64, b_val as u64)
    }

    fn find_slot(&self, value: usize, hash: u32) -> Result<(u32, u32), SiftError> {
        // SAFETY: `self.rs` is the live `GenKeyTable` owned by `self.owned`.
        let tbl = unsafe { self.rs.as_ref() };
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
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.vcx.as_ptr()) };
        let cpres = crate::plan::node::direct::datum_copy(value as u64, self.typbyval, self.typlen);
        drop(_old_mcxt);
        let copied = cpres? as usize;
        let val_bytes = if self.typbyval {
            0
        } else {
            crate::plan::node::direct::datum_size(copied as u64, self.typbyval, self.typlen)?
        };
        // SAFETY: `self.rs` is exclusively accessed through `&mut self`.
        let Some(code) = unsafe { self.rs.as_mut() }.insert(at, hash, copied, val_bytes) else {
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
            sift_r3_mcxt_reset(self.vcx.as_ptr());
            self.rs.as_mut().reset();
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
            sift_r3_mcxt_delete(vcx.as_ptr());
            sift_pg_base::pg::externs::sift_rs_owned_drop(owned.as_ptr());
        }
        pg_free(finfos.as_ptr().cast());
        pg_free(k_ptr.cast());
    }
}

pub fn sift_genkey_supported(typid: u32) -> bool {
    rs_out(|| genkey_supported(typid))
}
pub(crate) fn genkey_supported(typid: u32) -> Result<bool, SiftError> {
    let tc = ca::type_info(typid, None)?;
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
    unsafe {
        sift_pg_agg_abi::pwt_pg_leaves::c_try(|| {
            crate::hooks::sift_rec_flush_ht(
                ht,
                shape,
                buf,
                put_record::<F> as *const _,
                ptr::from_mut(&mut sink).cast(),
            )
        })?;
    }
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
pub(super) type SpillContext<'a> = PgRef<'a, HostMemCtx>;
pub(super) type Registration = ptr::NonNull<crate::plan::node::OwnedSlot>;

unsafe extern "C" fn drop_gspill_cb(p: *mut c_void) {
    // SAFETY: registered via `own_in_cx` with `Box::into_raw(RsGroupSpill)`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsGroupSpill<'_>>()) };
}
unsafe extern "C" fn drop_gspill_iter_cb(p: *mut c_void) {
    // SAFETY: registered via `own_in_cx` with `Box::into_raw(RsGroupSpillIter)`.
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsGroupSpillIter<'_, '_>>()) };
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
            let sp = Box::into_raw(RsGroupSpill::new(
                &*shape,
                PgRef::from_raw(cxt).ok_or_else(|| SiftError::invariant("missing group spill context"))?,
                buffer_budget,
            ));
            let slot = own_in_cx(cxt, sp.cast(), drop_gspill_cb)?;
            (*sp).owner = Registration::new(slot);
            Ok(sp)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_gspill_put_ht(sp: *mut sift_abi::handles::SiftGroupSpill, ht: *const CSiftSaltedHT) {
    // SAFETY: caller passes live `sp` and `ht` pointers.
    unsafe {
        rs_void(|| {
            let s = &mut *sp.cast::<RsGroupSpill<'_>>();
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
            let s = &mut *sp.cast::<RsGroupSpill<'_>>();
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
            let s = &mut *sp.cast::<RsGroupSpill<'_>>();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.cxt.as_ptr());
            let res = s.flush();
            drop(_old_mcxt);
            res
        });
    }
}
pub fn gspill_iter_begin_res<'a, 'shape>(
    sp: &'a mut RsGroupSpill<'shape>,
    budget: u64,
    consume: bool,
) -> Result<*mut RsGroupSpillIter<'a, 'shape>, SiftError> {
    let cxt = sp.cxt.as_ptr();
    // SAFETY: `cxt` is the live spill memory context owned by `sp`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cxt) };
    let it = Box::into_raw(RsGroupSpillIter::begin(sp, budget, consume)?);
    let slot = own_in_cx(cxt, it.cast(), drop_gspill_iter_cb)?;
    // SAFETY: the new iterator has not been published yet.
    unsafe { (*it).owner = Registration::new(slot) };
    Ok(it)
}
pub unsafe extern "C" fn sift_gspill_iter_begin(
    sp: *mut sift_abi::handles::SiftGroupSpill,
    budget: u64,
    consume: bool,
) -> *mut SiftGroupSpillIter {
    // SAFETY: caller passes a live `SiftGroupSpill` pointer.
    rs_out(|| gspill_iter_begin_res(unsafe { &mut *sp.cast::<RsGroupSpill<'_>>() }, budget, consume)).cast()
}
pub fn gspill_iter_next_res(it: &mut RsGroupSpillIter<'_, '_>) -> Result<*const CSiftSaltedHT, SiftError> {
    // SAFETY: `it.sp.cxt.as_ptr()` is the live spill memory context.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(it.sp.cxt.as_ptr()) };
    let res = it.next_ht();
    drop(_old_mcxt);
    res
}
pub unsafe extern "C" fn sift_gspill_iter_next(it: *mut SiftGroupSpillIter) -> *const CSiftSaltedHT {
    // SAFETY: caller passes a live `SiftGroupSpillIter` pointer.
    rs_out(|| gspill_iter_next_res(unsafe { &mut *it.cast::<RsGroupSpillIter<'_, '_>>() }))
}
pub unsafe fn gspill_iter_end_res(it: *mut RsGroupSpillIter<'_, '_>) {
    // SAFETY: caller transfers ownership of `it` created by `gspill_iter_begin_res`.
    unsafe {
        (*it).close();
        owned_drop((*it).owner.take().map_or(ptr::null_mut(), Registration::as_ptr));
    }
}
pub unsafe extern "C" fn sift_gspill_iter_end(it: *mut SiftGroupSpillIter) {
    // SAFETY: caller transfers ownership of `it`.
    unsafe { gspill_iter_end_res(it.cast()) };
}
pub unsafe fn gspill_free_res(sp: *mut RsGroupSpill<'_>) {
    // SAFETY: caller transfers ownership of `sp` created by `sift_gspill_new`.
    unsafe {
        let s = &mut *sp;
        let cxt = s.cxt.as_ptr();
        s.close();
        if let Some(slot) = s.owner.take() {
            owned_drop(slot.as_ptr());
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
pub unsafe fn sift_genkey_intern(k: NodeOpt<'_>, value: usize) -> u32 {
    // SAFETY: caller passes a live `RsGenKey` pointer.
    rs_out(|| unsafe { &mut *k.as_ptr().cast::<RsGenKey<'_>>() }.intern(value))
}
pub unsafe fn sift_genkey_free(k: *mut sift_abi::PgNode) {
    // SAFETY: caller transfers ownership of `k`.
    unsafe { RsGenKey::free_raw(k.cast()) };
}
