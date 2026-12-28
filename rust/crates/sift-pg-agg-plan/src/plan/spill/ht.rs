use crate::c::sift_host_hash_bytes;
use crate::plan::group::generic_keys::genkey_ref_inner;
use crate::plan::node::ca;
use crate::plan::node::ca::Request;
use crate::plan::node::{
    BITOID, CASHOID, OwnedSlot, VARBITOID, own_in_cx, owned_drop, pg_alloc_cx, pg_free,
    pg_mcxt_create, rs_out, rs_void,
};
use crate::plan::spill::iter_abi::{
    gspill_iter_begin_inner, gspill_iter_close_inner, gspill_iter_cxt_inner,
    gspill_iter_drop_mem_inner, gspill_iter_next_inner, gspill_iter_owned_inner,
    gspill_iter_set_owned_inner,
};
use crate::plan::spill::set::{
    BsortCmpFn, SiftRecPutFn, gspill_close_inner, gspill_cxt_inner, gspill_drop_mem_inner,
    gspill_flush_inner, gspill_new_inner, gspill_owned_inner, gspill_put_bucket_ht_inner,
    gspill_put_ht_inner, gspill_set_owned_inner,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftGroupSpillIter;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_ht::distinct::genkey::GenKeyTable;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_current as sift_r3_mcxt_current;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use sift_pg_agg_abi::externs::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
use sift_pg_agg_abi::vector::{
    CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT,
};
/* ---- 2. SiftGenKey (offset 0 MUST stay `*mut GenKeyTable` for ht_generic direct exports) ---- */
#[repr(C)]
pub(crate) struct RsGenKey {
    rs: *mut GenKeyTable,
    owned: *mut OwnedSlot,
    typid: u32,
    collid: u32,
    typlen: i16,
    typbyval: bool,
    by_image: bool,
    finfos: *mut sift_abi::handles::FmgrInfo,
    finfo_sz: usize,
    cx: *mut HostMemCtx,
    vcx: *mut c_void,
}
unsafe extern "C" fn drop_genkey_table(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<GenKeyTable>()) });
    }
}
pub fn sift_genkey_supported(typid: u32) -> bool {
    rs_out(|| genkey_supported(typid))
}
pub(crate) fn genkey_supported(typid: u32) -> Result<bool, SiftError> {
    let tc = sift_pg_base::req!(ca::Type; oid0: typid).run()?;
    Ok(tc.flag0 && (tc.flag1 || matches!(typid, CASHOID | BITOID | VARBITOID)))
}
pub fn genkey_new_res(
    cx: *mut HostMemCtx,
    typid: u32,
    collid: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let probe = sift_pg_base::req!(ca::Type; oid0: typid).run()?;
    let fsz = probe.value0 as usize;
    let finfos = pg_alloc_cx(cx, 3 * fsz, 8, true)?.cast::<sift_abi::handles::FmgrInfo>();
    let tc =
        sift_pg_base::req!(ca::Type; oid0: typid, arg0: finfos.cast(), arg1: cx.cast()).run()?;
    let k =
        pg_alloc_cx(cx, size_of::<RsGenKey>(), align_of::<RsGenKey>(), true)?.cast::<RsGenKey>();
    let tbl = Box::into_raw(Box::new(GenKeyTable::new()));
    let owned = own_in_cx(cx, tbl.cast(), drop_genkey_table)?;
    let vcx = pg_mcxt_create(0, cx, c"sift generic key values")?;
    unsafe {
        *k = RsGenKey {
            rs: tbl,
            owned,
            typid,
            collid,
            typlen: tc.index0 as i16,
            typbyval: tc.flag2,
            by_image: !tc.flag1,
            finfos,
            finfo_sz: fsz,
            cx,
            vcx: vcx.cast(),
        };
    }
    Ok(k.cast())
}
pub unsafe fn sift_genkey_new(
    cx: *mut HostMemCtx,
    typid: u32,
    collid: u32,
) -> *mut sift_abi::PgNode {
    rs_out(|| genkey_new_res(cx, typid, collid))
}
pub(crate) fn genkey_value_hash_res(k_ptr: *mut RsGenKey, value: usize) -> Result<u32, SiftError> {
    let k = unsafe { &*k_ptr };
    if k.by_image && k.typbyval {
        return Ok(unsafe {
            sift_host_hash_bytes((&raw const value).cast::<u8>(), k.typlen as usize)
        });
    }
    if k.by_image {
        let p = value as *const u8;
        let b0 = unsafe { *p };
        let (data, len) = if (b0 & 0x01) != 0 {
            (unsafe { p.add(1) }, usize::from(b0 >> 1) - 1)
        } else {
            let hdr = unsafe { ptr::read_unaligned(p.cast::<u32>()) };
            (unsafe { p.add(4) }, ((hdr >> 2) as usize) - 4)
        };
        return Ok(unsafe { sift_host_hash_bytes(data, len) });
    }
    let mut a = ca::CollationCall::default();
    a.oid0 = 0;
    a.arg0 = k.finfos.cast();
    a.oid1 = k.collid;
    a.value0 = value as u64;
    a.execute()?;
    Ok(a.oid2)
}
pub(crate) fn genkey_equal_res(
    k_ptr: *mut RsGenKey,
    a_val: usize,
    b_val: usize,
) -> Result<bool, SiftError> {
    let k = unsafe { &*k_ptr };
    let mut ca = ca::CollationCall::default();
    ca.oid0 = 1;
    ca.arg0 = unsafe { k.finfos.byte_add(k.finfo_sz).cast() };
    ca.oid1 = k.collid;
    ca.value0 = a_val as u64;
    ca.value1 = b_val as u64;
    ca.execute()?;
    Ok(ca.oid2 != 0)
}
fn genkey_find_slot(
    k_ptr: *mut sift_abi::PgNode,
    value: usize,
    hash: u32,
) -> Result<(u32, u32), SiftError> {
    let mut at = unsafe { genkey_ref_inner(k_ptr) }.probe_start(hash);
    loop {
        let hit = unsafe { genkey_ref_inner(k_ptr) }.probe_next(hash, &mut at);
        let Some((code, cand)) = hit else {
            return Ok((0, at));
        };
        if genkey_equal_res(k_ptr.cast(), cand, value)? {
            return Ok((code, at));
        }
    }
}
pub fn genkey_find_res(k_ptr: *mut sift_abi::PgNode, value: usize) -> Result<u32, SiftError> {
    let h = genkey_value_hash_res(k_ptr.cast(), value)?;
    Ok(genkey_find_slot(k_ptr, value, h)?.0)
}
pub(crate) fn genkey_intern_res(k_ptr: *mut RsGenKey, value: usize) -> Result<u32, SiftError> {
    let hash = genkey_value_hash_res(k_ptr, value)?;
    let (found, at) = genkey_find_slot(k_ptr.cast(), value, hash)?;
    if found != 0 {
        return Ok(found);
    }
    let (vcx, byval, typlen, tbl) = unsafe {
        let k = &*k_ptr;
        (k.vcx, k.typbyval, k.typlen, k.rs)
    };
    let old = unsafe { sift_r3_mcxt_switch(vcx.cast::<HostMemCtx>()) };
    let mut cp = ca::DatumStorage::default();
    cp.oid0 = 0;
    cp.value0 = value as u64;
    cp.flag0 = byval;
    cp.index0 = i32::from(typlen);
    let cpres = cp.execute();
    unsafe { sift_r3_mcxt_switch(old) };
    cpres?;
    let copied = cp.value0 as usize;
    let val_bytes = if byval {
        0
    } else {
        let mut sa = ca::DatumStorage::default();
        sa.oid0 = 2;
        sa.value0 = copied as u64;
        sa.flag0 = byval;
        sa.index0 = i32::from(typlen);
        sa.execute()?;
        sa.value0
    };
    let Some(code) = unsafe { &mut *tbl }.insert(at, hash, copied, val_bytes) else {
        return Err(SiftError::limit(
            "an aggregate key column has more distinct values than one interner holds",
            "Group by fewer keys, or run the statement with sift.enable_agg = off.",
        ));
    };
    Ok(code)
}
pub unsafe fn sift_genkey_intern(k: *mut sift_abi::PgNode, value: usize) -> u32 {
    rs_out(|| genkey_intern_res(k.cast(), value))
}
pub(crate) fn genkey_reset_res(k_ptr: *mut RsGenKey) {
    let k = unsafe { &*k_ptr };
    unsafe {
        sift_r3_mcxt_reset(k.vcx.cast::<HostMemCtx>());
        (*k.rs).reset();
    }
}
pub(crate) fn genkey_free_res(k_ptr: *mut RsGenKey) {
    if k_ptr.is_null() {
        return;
    }
    let (vcx, owned, finfos) = unsafe {
        let k = &*k_ptr;
        (k.vcx, k.owned, k.finfos)
    };
    unsafe {
        sift_r3_mcxt_delete(vcx.cast::<HostMemCtx>());
        owned_drop(owned);
    }
    pg_free(finfos.cast());
    pg_free(k_ptr.cast());
}
pub unsafe fn sift_genkey_free(k: *mut sift_abi::PgNode) {
    genkey_free_res(k.cast());
}
pub unsafe fn buffile_tell(f: *mut HostBufFile, fn_out: &mut i32, off_out: &mut i64) {
    let mut a = ca::Tell::default();
    a.arg0 = f.cast();
    let _ = a.execute();
    *fn_out = a.index0;
    *off_out = a.number0;
}
pub unsafe fn buffile_read_maybe_eof(
    f: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    eof_ok: bool,
    nread_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = ca::Read::default();
        a.arg0 = f.cast();
        a.arg1 = dst.cast();
        a.value0 = len as u64;
        a.flag0 = eof_ok;
        let st = a.execute_raw(err);
        if st == SiftStatus::Ok {
            *nread_out = a.value0 as usize;
        }
        st
    }
}
pub unsafe fn buffile_seek_block(
    f: *mut HostBufFile,
    blknum: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = ca::Seek::default();
    a.arg0 = f.cast();
    a.number0 = blknum;
    unsafe { a.execute_raw(err) }
}
pub unsafe fn rec_flush_ht(
    ht: *const CSiftSaltedHT,
    shape: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    put: SiftRecPutFn,
    arg: *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = ca::GroupUpdate::default();
    a.oid0 = 12;
    a.flag0 = true;
    a.arg0 = ht.cast_mut().cast();
    a.arg1 = shape.cast_mut().cast();
    a.arg2 = buf.cast();
    a.arg3 = core::ptr::with_exposed_provenance_mut(put as usize);
    a.arg4 = arg;
    unsafe { a.execute_raw(err) }
}
pub unsafe fn rec_table_init(
    ht: *mut CSiftSaltedHT,
    slots: u32,
    shape: *const CSiftRadixShape,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = ca::GroupUpdate::default();
    a.oid0 = 13;
    a.flag0 = true;
    a.arg0 = ht.cast();
    a.oid1 = slots;
    a.arg1 = shape.cast_mut().cast();
    unsafe { a.execute_raw(err) }
}
pub unsafe fn rec_merge(m: *mut CSiftRecMerge, rec: *const u8, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = ca::GroupUpdate::default();
    a.oid0 = 13;
    a.flag1 = true;
    a.arg0 = m.cast();
    a.arg1 = rec.cast_mut().cast();
    unsafe { a.execute_raw(err) }
}
pub unsafe fn rec_merge_state(
    m: *mut CSiftRecMerge,
    rec: *const u8,
    slot_out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = ca::GroupUpdate::default();
        a.oid0 = 13;
        a.arg0 = m.cast();
        a.arg1 = rec.cast_mut().cast();
        let st = a.execute_raw(err);
        if st == SiftStatus::Ok {
            *slot_out = a.arg2.cast();
        }
        st
    }
}
pub unsafe fn rec_distinct_count(
    m: *mut CSiftRecMerge,
    slot: *mut CSiftAggSlot64,
    count: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = ca::GroupUpdate::default();
    a.oid0 = 12;
    a.arg0 = m.cast();
    a.arg1 = slot.cast();
    a.value0 = count;
    unsafe { a.execute_raw(err) }
}
pub unsafe fn shape_part_begin(sh: *const CSiftRadixShape, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = ca::GroupUpdate::default();
    a.oid0 = 14;
    a.flag0 = true;
    a.arg0 = sh.cast_mut().cast();
    unsafe { a.execute_raw(err) }
}
pub unsafe fn shape_held(
    sh: *const CSiftRadixShape,
    held_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = ca::GroupUpdate::default();
        a.oid0 = 14;
        a.arg0 = sh.cast_mut().cast();
        let st = a.execute_raw(err);
        if st == SiftStatus::Ok {
            *held_out = a.value0;
        }
        st
    }
}
pub unsafe fn bsort_begin_raw(
    cxt: *mut HostMemCtx,
    budget: u64,
    cmp: BsortCmpFn,
    arg: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = ca::PathRuntime::default();
    a.oid0 = 9;
    a.index0 = 6;
    a.arg0 = cxt.cast();
    a.value0 = budget;
    a.arg1 = core::ptr::with_exposed_provenance_mut(cmp as usize);
    a.arg3 = arg;
    let st = unsafe { a.execute_raw(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.arg2 };
    }
    st
}
pub unsafe fn bsort_put_raw(
    bs: *mut sift_abi::PgNode,
    hash: u64,
    rec: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = ca::PathRuntime::default();
    a.oid0 = 9;
    a.index0 = 4;
    a.arg0 = bs;
    a.value0 = hash;
    a.arg1 = rec.cast_mut().cast();
    a.oid1 = len;
    unsafe { a.execute_raw(err) }
}
pub unsafe fn bsort_finish(bs: *mut sift_abi::PgNode, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = ca::PathRuntime::default();
    a.oid0 = 9;
    a.index0 = 5;
    a.arg0 = bs;
    unsafe { a.execute_raw(err) }
}
pub unsafe fn bsort_next_raw(
    bs: *mut sift_abi::PgNode,
    rec_out: *mut *const u8,
    len_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = ca::PathRuntime::default();
        a.oid0 = 9;
        a.index0 = 2;
        a.arg0 = bs;
        let st = a.execute_raw(err);
        if st == SiftStatus::Ok {
            *rec_out = a.arg1.cast::<u8>();
            *len_out = a.oid1;
            *found_out = a.flag0;
        }
        st
    }
}
pub fn spill_phase_visit(is_read: bool) {
    let mut a = ca::Phase::default();
    a.index0 = if is_read { 1 } else { 2 };
    let _ = a.execute();
}
/* ---- 4. SiftGroupSpill public C-ABI entrypoints ---- */
unsafe extern "C" fn drop_gspill_cb(p: *mut c_void) {
    unsafe { gspill_drop_mem_inner(p.cast()) };
}
unsafe extern "C" fn drop_gspill_iter_cb(p: *mut c_void) {
    unsafe { gspill_iter_drop_mem_inner(p.cast()) };
}
pub unsafe extern "C" fn sift_gspill_new(
    shape: *const CSiftRadixShape,
    buffer_budget: u64,
) -> *mut sift_abi::handles::SiftGroupSpill {
    rs_out(|| {
        let cur = unsafe { sift_r3_mcxt_current() };
        let cxt = pg_mcxt_create(3, cur, c"group spill")?;
        let sp = unsafe { gspill_new_inner(shape, cxt, buffer_budget) };
        let slot = own_in_cx(cxt, sp.cast(), drop_gspill_cb)?;
        unsafe { gspill_set_owned_inner(sp.cast(), slot.cast()) };
        Ok(sp)
    })
    .cast()
}
pub unsafe extern "C" fn sift_gspill_put_ht(
    sp: *mut sift_abi::handles::SiftGroupSpill,
    ht: *const CSiftSaltedHT,
) {
    rs_void(|| {
        let old = unsafe { sift_r3_mcxt_switch(gspill_cxt_inner(sp.cast())) };
        let res = crate::guard::call_host(|eb| unsafe { gspill_put_ht_inner(sp.cast(), ht, eb) });
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}
pub unsafe fn sift_gspill_put_bucket_ht(
    sp: *mut sift_abi::handles::SiftGroupSpill,
    bucket: u32,
    ht: *const CSiftSaltedHT,
) {
    rs_void(|| {
        let old = unsafe { sift_r3_mcxt_switch(gspill_cxt_inner(sp.cast())) };
        let res = crate::guard::call_host(|eb| unsafe {
            gspill_put_bucket_ht_inner(sp.cast(), bucket, ht, eb)
        });
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}
pub unsafe fn sift_gspill_flush(sp: *mut sift_abi::handles::SiftGroupSpill) {
    rs_void(|| {
        let old = unsafe { sift_r3_mcxt_switch(gspill_cxt_inner(sp.cast())) };
        let res = crate::guard::call_host(|eb| unsafe { gspill_flush_inner(sp.cast(), eb) });
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}
pub fn gspill_iter_begin_res(
    sp: *mut sift_abi::handles::SiftAggSpec,
    budget: u64,
    consume: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cxt = unsafe { gspill_cxt_inner(sp.cast()) };
    let old = unsafe { sift_r3_mcxt_switch(cxt) };
    let mut it = ptr::null_mut();
    let res = crate::guard::call_host(|eb| unsafe {
        gspill_iter_begin_inner(sp.cast(), budget, consume, &mut it, eb)
    });
    if res.is_ok() {
        if let Ok(slot) = own_in_cx(cxt, it.cast(), drop_gspill_iter_cb) {
            unsafe { gspill_iter_set_owned_inner(it.cast(), slot.cast()) };
        }
    }
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    Ok(it)
}
pub unsafe extern "C" fn sift_gspill_iter_begin(
    sp: *mut sift_abi::handles::SiftGroupSpill,
    budget: u64,
    consume: bool,
) -> *mut SiftGroupSpillIter {
    rs_out(|| gspill_iter_begin_res(sp.cast(), budget, consume)).cast()
}
pub fn gspill_iter_next_res(it: *mut sift_abi::PgNode) -> Result<*const CSiftSaltedHT, SiftError> {
    let old = unsafe { sift_r3_mcxt_switch(gspill_iter_cxt_inner(it.cast())) };
    let mut out = ptr::null();
    let res =
        crate::guard::call_host(|eb| unsafe { gspill_iter_next_inner(it.cast(), &mut out, eb) });
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    Ok(out)
}
pub unsafe extern "C" fn sift_gspill_iter_next(
    it: *mut SiftGroupSpillIter,
) -> *const CSiftSaltedHT {
    rs_out(|| gspill_iter_next_res(it.cast()))
}
pub fn gspill_iter_end_res(it: *mut sift_abi::PgNode) {
    let slot = unsafe { gspill_iter_owned_inner(it.cast()).cast::<OwnedSlot>() };
    unsafe {
        gspill_iter_close_inner(it.cast());
        owned_drop(slot);
    }
}
pub unsafe extern "C" fn sift_gspill_iter_end(it: *mut SiftGroupSpillIter) {
    gspill_iter_end_res(it.cast());
}
pub fn gspill_free_res(sp: *mut sift_abi::handles::SiftAggSpec) {
    let cxt = unsafe { gspill_cxt_inner(sp.cast()) };
    let slot = unsafe { gspill_owned_inner(sp.cast()).cast::<OwnedSlot>() };
    unsafe {
        gspill_close_inner(sp.cast());
        owned_drop(slot);
        sift_r3_mcxt_delete(cxt);
    }
}
pub unsafe extern "C" fn sift_gspill_free(sp: *mut sift_abi::handles::SiftGroupSpill) {
    gspill_free_res(sp.cast());
}
