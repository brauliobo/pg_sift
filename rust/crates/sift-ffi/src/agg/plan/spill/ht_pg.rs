//! Live C-ABI cutover for `SiftGenKey`, `r3_*` spill leaves, and `SiftGroupSpill`
//! (`src/agg/ht/{generic,spill}.h`).

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_ht::distinct::genkey::GenKeyTable;

use crate::agg::plan::group::generic_keys::genkey_ref_inner;
use crate::agg::plan::order::bsort::sift_bsort_end;
use crate::agg::plan::spill::iter_abi::{
    gspill_iter_begin_inner, gspill_iter_close_inner, gspill_iter_cxt_inner,
    gspill_iter_drop_mem_inner, gspill_iter_next_inner, gspill_iter_owned_inner,
    gspill_iter_set_owned_inner,
};
use crate::agg::plan::spill::set::{
    BsortCmpFn, SiftRecPutFn, gspill_close_inner, gspill_cxt_inner, gspill_drop_mem_inner,
    gspill_flush_inner, gspill_new_inner, gspill_owned_inner, gspill_put_bucket_ht_inner,
    gspill_put_ht_inner, gspill_set_owned_inner,
};
use crate::c_host::sift_host_hash_bytes;
use crate::flip5_agg_exec::{
    CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT,
};
use crate::r3_aex_ffi::{
    sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
};

use crate::agg::plan::node::{
    BITOID, CASHOID, CoreAArgs, OwnedSlot, VARBITOID, ca_op, own_in_cx, owned_drop, pg_alloc_cx,
    pg_free, pg_mcxt_create, rs_out, rs_void,
};

/* ---- 2. SiftGenKey (offset 0 MUST stay `*mut GenKeyTable` for ht_generic direct exports) ---- */

#[repr(C)]
struct RsGenKey {
    rs: *mut GenKeyTable,
    owned: *mut OwnedSlot,
    typid: u32,
    collid: u32,
    typlen: i16,
    typbyval: bool,
    by_image: bool,
    finfos: *mut c_void,
    finfo_sz: usize,
    cx: *mut c_void,
    vcx: *mut c_void,
}

unsafe extern "C" fn drop_genkey_table(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated by `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<GenKeyTable>()) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_genkey_supported(typid: u32) -> bool {
    rs_out(|| {
        let tc = crate::agg::plan::node::ca_call(7, typid, 0, ptr::null_mut(), ptr::null_mut())?;
        Ok(tc.b[0] && (tc.b[1] || matches!(typid, CASHOID | BITOID | VARBITOID)))
    })
}

pub(crate) fn genkey_new_res(
    cx: *mut c_void,
    typid: u32,
    collid: u32,
) -> Result<*mut c_void, SiftError> {
    let probe = crate::agg::plan::node::ca_call(7, typid, 0, ptr::null_mut(), ptr::null_mut())?;
    let fsz = probe.u[0] as usize;
    let finfos = pg_alloc_cx(cx, 3 * fsz, 8, true)?;
    let tc = crate::agg::plan::node::ca_call(7, typid, 0, finfos, cx)?;
    let k =
        pg_alloc_cx(cx, size_of::<RsGenKey>(), align_of::<RsGenKey>(), true)?.cast::<RsGenKey>();
    let tbl = Box::into_raw(Box::new(GenKeyTable::new()));
    let owned = own_in_cx(cx, tbl.cast(), drop_genkey_table)?;
    let vcx = pg_mcxt_create(0, cx, c"sift generic key values")?;
    // SAFETY: `k` is freshly allocated.
    unsafe {
        *k = RsGenKey {
            rs: tbl,
            owned,
            typid,
            collid,
            typlen: tc.s[0] as i16,
            typbyval: tc.b[2],
            by_image: !tc.b[1],
            finfos,
            finfo_sz: fsz,
            cx,
            vcx,
        };
    }
    Ok(k.cast())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_new(cx: *mut c_void, typid: u32, collid: u32) -> *mut c_void {
    rs_out(|| genkey_new_res(cx, typid, collid))
}

pub(crate) fn genkey_value_hash_res(k_ptr: *mut c_void, value: usize) -> Result<u32, SiftError> {
    // SAFETY: `k_ptr` is a valid `RsGenKey`.
    let k = unsafe { &*k_ptr.cast::<RsGenKey>() };
    if k.by_image && k.typbyval {
        return Ok(unsafe {
            sift_host_hash_bytes((&raw const value).cast::<u8>(), k.typlen as usize)
        });
    }
    if k.by_image {
        let p = value as *const u8;
        // SAFETY: `p` points to a PG varlena.
        let b0 = unsafe { *p };
        let (data, len) = if (b0 & 0x01) != 0 {
            (unsafe { p.add(1) }, usize::from(b0 >> 1) - 1)
        } else {
            let hdr = unsafe { ptr::read_unaligned(p.cast::<u32>()) };
            (unsafe { p.add(4) }, ((hdr >> 2) as usize) - 4)
        };
        return Ok(unsafe { sift_host_hash_bytes(data, len) });
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 0;
    a.p[0] = k.finfos;
    a.w[1] = k.collid;
    a.u[0] = value as u64;
    ca_op(8, &mut a)?;
    Ok(a.w[2])
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_value_hash(k: *mut c_void, value: usize) -> u32 {
    rs_out(|| genkey_value_hash_res(k, value))
}

pub(crate) fn genkey_equal_res(
    k_ptr: *mut c_void,
    a_val: usize,
    b_val: usize,
) -> Result<bool, SiftError> {
    // SAFETY: `k_ptr` is a valid `RsGenKey`.
    let k = unsafe { &*k_ptr.cast::<RsGenKey>() };
    let mut ca = CoreAArgs::default();
    ca.w[0] = 1;
    // SAFETY: `finfos` has 3 `FmgrInfo` slots; slot 1 is `eq_fn`.
    ca.p[0] = unsafe { k.finfos.cast::<u8>().add(k.finfo_sz).cast() };
    ca.w[1] = k.collid;
    ca.u[0] = a_val as u64;
    ca.u[1] = b_val as u64;
    ca_op(8, &mut ca)?;
    Ok(ca.w[2] != 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_equal(k: *mut c_void, a: usize, b: usize) -> bool {
    rs_out(|| genkey_equal_res(k, a, b))
}

fn genkey_find_slot(k_ptr: *mut c_void, value: usize, hash: u32) -> Result<(u32, u32), SiftError> {
    // SAFETY: `k_ptr` is a valid `RsGenKey`.
    let mut at = unsafe { genkey_ref_inner(k_ptr) }.probe_start(hash);
    loop {
        let hit = unsafe { genkey_ref_inner(k_ptr) }.probe_next(hash, &mut at);
        let Some((code, cand)) = hit else {
            return Ok((0, at));
        };
        if genkey_equal_res(k_ptr, cand, value)? {
            return Ok((code, at));
        }
    }
}

pub(crate) fn genkey_find_res(k_ptr: *mut c_void, value: usize) -> Result<u32, SiftError> {
    let h = genkey_value_hash_res(k_ptr, value)?;
    Ok(genkey_find_slot(k_ptr, value, h)?.0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_find(k: *mut c_void, value: usize) -> u32 {
    rs_out(|| genkey_find_res(k, value))
}

pub(crate) fn genkey_intern_res(k_ptr: *mut c_void, value: usize) -> Result<u32, SiftError> {
    let hash = genkey_value_hash_res(k_ptr, value)?;
    let (found, at) = genkey_find_slot(k_ptr, value, hash)?;
    if found != 0 {
        return Ok(found);
    }
    // SAFETY: `k_ptr` is a valid `RsGenKey`.
    let (vcx, byval, typlen, tbl) = unsafe {
        let k = &*k_ptr.cast::<RsGenKey>();
        (k.vcx, k.typbyval, k.typlen, k.rs)
    };
    let old = unsafe { sift_r3_mcxt_switch(vcx.cast::<HostMemCtx>()) };
    let mut cp = CoreAArgs::default();
    cp.w[0] = 0;
    cp.u[0] = value as u64;
    cp.b[0] = byval;
    cp.s[0] = i32::from(typlen);
    let cpres = ca_op(3, &mut cp);
    unsafe { sift_r3_mcxt_switch(old) };
    cpres?;
    let copied = cp.u[0] as usize;
    let val_bytes = if byval {
        0
    } else {
        let mut sa = CoreAArgs::default();
        sa.w[0] = 2;
        sa.u[0] = copied as u64;
        sa.b[0] = byval;
        sa.s[0] = i32::from(typlen);
        ca_op(3, &mut sa)?;
        sa.u[0]
    };
    // SAFETY: `tbl` is a live `GenKeyTable`.
    let Some(code) = unsafe { &mut *tbl }.insert(at, hash, copied, val_bytes) else {
        return Err(SiftError::limit(
            "an aggregate key column has more distinct values than one interner holds",
            "Group by fewer keys, or run the statement with sift.enable_agg = off.",
        ));
    };
    Ok(code)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_intern(k: *mut c_void, value: usize) -> u32 {
    rs_out(|| genkey_intern_res(k, value))
}

pub(crate) fn genkey_reset_res(k_ptr: *mut c_void) {
    // SAFETY: `k_ptr` is a valid `RsGenKey`.
    let k = unsafe { &*k_ptr.cast::<RsGenKey>() };
    unsafe {
        sift_r3_mcxt_reset(k.vcx.cast::<HostMemCtx>());
        (*k.rs).reset();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_reset(k: *mut c_void) {
    genkey_reset_res(k);
}

pub(crate) fn genkey_free_res(k_ptr: *mut c_void) {
    if k_ptr.is_null() {
        return;
    }
    // SAFETY: `k_ptr` is a valid `RsGenKey`.
    let (vcx, owned, finfos) = unsafe {
        let k = &*k_ptr.cast::<RsGenKey>();
        (k.vcx, k.owned, k.finfos)
    };
    unsafe {
        sift_r3_mcxt_delete(vcx.cast::<HostMemCtx>());
        owned_drop(owned);
    }
    pg_free(finfos);
    pg_free(k_ptr);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_free(k: *mut c_void) {
    genkey_free_res(k);
}

/* ---- 3. Direct Rust replacements for `sift_r3_*` callbacks used by `ht_spill.rs` / `ht_spill_iter.rs` ---- */

pub(crate) unsafe fn r3_buffile_tell(f: *mut HostBufFile, fn_out: *mut i32, off_out: *mut i64) {
    let mut a = CoreAArgs::default();
    a.w[0] = 2;
    a.p[0] = f.cast();
    let _ = ca_op(9, &mut a);
    unsafe {
        *fn_out = a.s[0];
        *off_out = a.i[0];
    }
}

pub(crate) unsafe fn r3_buffile_read_maybe_eof(
    f: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    eof_ok: bool,
    nread_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.p[0] = f.cast();
    a.p[1] = dst.cast();
    a.u[0] = len as u64;
    a.b[0] = eof_ok;
    let st = unsafe { crate::agg::plan::node::ca_op_raw(9, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *nread_out = a.u[0] as usize };
    }
    st
}

pub(crate) unsafe fn r3_buffile_seek_block(
    f: *mut HostBufFile,
    blknum: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 4;
    a.p[0] = f.cast();
    a.i[0] = blknum;
    unsafe { crate::agg::plan::node::ca_op_raw(9, &mut a, err) }
}

pub(crate) unsafe fn r3_rec_flush_ht(
    ht: *const CSiftSaltedHT,
    shape: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    put: SiftRecPutFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 12;
    a.b[0] = true;
    a.p[0] = ht.cast_mut().cast();
    a.p[1] = shape.cast_mut().cast();
    a.p[2] = buf.cast();
    a.p[3] = put as usize as *mut c_void;
    a.p[4] = arg;
    unsafe { crate::agg::plan::node::ca_op_raw(34, &mut a, err) }
}

pub(crate) unsafe fn r3_rec_table_init(
    ht: *mut CSiftSaltedHT,
    slots: u32,
    shape: *const CSiftRadixShape,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 13;
    a.b[0] = true;
    a.p[0] = ht.cast();
    a.w[1] = slots;
    a.p[1] = shape.cast_mut().cast();
    unsafe { crate::agg::plan::node::ca_op_raw(34, &mut a, err) }
}

pub(crate) unsafe fn r3_rec_merge(
    m: *mut CSiftRecMerge,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 13;
    a.b[1] = true;
    a.p[0] = m.cast();
    a.p[1] = rec.cast_mut().cast();
    unsafe { crate::agg::plan::node::ca_op_raw(34, &mut a, err) }
}

pub(crate) unsafe fn r3_rec_merge_state(
    m: *mut CSiftRecMerge,
    rec: *const u8,
    slot_out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 13;
    a.p[0] = m.cast();
    a.p[1] = rec.cast_mut().cast();
    let st = unsafe { crate::agg::plan::node::ca_op_raw(34, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *slot_out = a.p[2].cast() };
    }
    st
}

pub(crate) unsafe fn r3_rec_distinct_count(
    m: *mut CSiftRecMerge,
    slot: *mut CSiftAggSlot64,
    count: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 12;
    a.p[0] = m.cast();
    a.p[1] = slot.cast();
    a.u[0] = count;
    unsafe { crate::agg::plan::node::ca_op_raw(34, &mut a, err) }
}

pub(crate) unsafe fn r3_shape_part_begin(
    sh: *const CSiftRadixShape,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 14;
    a.b[0] = true;
    a.p[0] = sh.cast_mut().cast();
    unsafe { crate::agg::plan::node::ca_op_raw(34, &mut a, err) }
}

pub(crate) unsafe fn r3_shape_held(
    sh: *const CSiftRadixShape,
    held_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 14;
    a.p[0] = sh.cast_mut().cast();
    let st = unsafe { crate::agg::plan::node::ca_op_raw(34, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *held_out = a.u[0] };
    }
    st
}

pub(crate) unsafe fn r3_bsort_begin_raw(
    cxt: *mut HostMemCtx,
    budget: u64,
    cmp: BsortCmpFn,
    arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 9;
    a.s[0] = 6;
    a.p[0] = cxt.cast();
    a.u[0] = budget;
    a.p[1] = cmp as usize as *mut c_void;
    a.p[3] = arg;
    let st = unsafe { crate::agg::plan::node::ca_op_raw(32, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[2] };
    }
    st
}

pub(crate) unsafe fn r3_bsort_put_raw(
    bs: *mut c_void,
    hash: u64,
    rec: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 9;
    a.s[0] = 4;
    a.p[0] = bs;
    a.u[0] = hash;
    a.p[1] = rec.cast_mut().cast();
    a.w[1] = len;
    unsafe { crate::agg::plan::node::ca_op_raw(32, &mut a, err) }
}

pub(crate) unsafe fn r3_bsort_finish(bs: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 9;
    a.s[0] = 5;
    a.p[0] = bs;
    unsafe { crate::agg::plan::node::ca_op_raw(32, &mut a, err) }
}

pub(crate) unsafe fn r3_bsort_next_raw(
    bs: *mut c_void,
    rec_out: *mut *const u8,
    len_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CoreAArgs::default();
    a.w[0] = 9;
    a.s[0] = 2;
    a.p[0] = bs;
    let st = unsafe { crate::agg::plan::node::ca_op_raw(32, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *rec_out = a.p[1].cast::<u8>();
            *len_out = a.w[1];
            *found_out = a.b[0];
        }
    }
    st
}

pub(crate) unsafe fn r3_bsort_end(bs: *mut c_void) {
    unsafe { sift_bsort_end(bs.cast()) };
}

pub(crate) unsafe fn r3_spill_phase_visit(is_read: bool) {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.s[0] = if is_read { 1 } else { 2 };
    let _ = ca_op(18, &mut a);
}

/* ---- 4. SiftGroupSpill public C-ABI entrypoints ---- */

unsafe extern "C" fn drop_gspill_cb(p: *mut c_void) {
    unsafe { gspill_drop_mem_inner(p) };
}

unsafe extern "C" fn drop_gspill_iter_cb(p: *mut c_void) {
    unsafe { gspill_iter_drop_mem_inner(p) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_new(
    shape: *const CSiftRadixShape,
    buffer_budget: u64,
) -> *mut c_void {
    rs_out(|| {
        let cur = unsafe { sift_r3_mcxt_current() };
        let cxt = pg_mcxt_create(3, cur.cast(), c"group spill")?;
        let sp = unsafe { gspill_new_inner(shape, cxt.cast::<HostMemCtx>(), buffer_budget) };
        let slot = own_in_cx(cxt, sp, drop_gspill_cb)?;
        unsafe { gspill_set_owned_inner(sp, slot.cast()) };
        Ok(sp)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_put_ht(sp: *mut c_void, ht: *const CSiftSaltedHT) {
    rs_void(|| {
        let old = unsafe { sift_r3_mcxt_switch(gspill_cxt_inner(sp)) };
        let res = crate::guard::host_try(|eb| unsafe { gspill_put_ht_inner(sp, ht, eb) });
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_put_bucket_ht(
    sp: *mut c_void,
    bucket: u32,
    ht: *const CSiftSaltedHT,
) {
    rs_void(|| {
        let old = unsafe { sift_r3_mcxt_switch(gspill_cxt_inner(sp)) };
        let res =
            crate::guard::host_try(|eb| unsafe { gspill_put_bucket_ht_inner(sp, bucket, ht, eb) });
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_flush(sp: *mut c_void) {
    rs_void(|| {
        let old = unsafe { sift_r3_mcxt_switch(gspill_cxt_inner(sp)) };
        let res = crate::guard::host_try(|eb| unsafe { gspill_flush_inner(sp, eb) });
        unsafe { sift_r3_mcxt_switch(old) };
        res
    });
}

pub(crate) fn gspill_iter_begin_res(
    sp: *mut c_void,
    budget: u64,
    consume: bool,
) -> Result<*mut c_void, SiftError> {
    let cxt = unsafe { gspill_cxt_inner(sp) };
    let old = unsafe { sift_r3_mcxt_switch(cxt) };
    let mut it = ptr::null_mut();
    let res = crate::guard::host_try(|eb| unsafe {
        gspill_iter_begin_inner(sp, budget, consume, &mut it, eb)
    });
    if res.is_ok() {
        if let Ok(slot) = own_in_cx(cxt.cast(), it, drop_gspill_iter_cb) {
            unsafe { gspill_iter_set_owned_inner(it, slot.cast()) };
        }
    }
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    Ok(it)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_iter_begin(
    sp: *mut c_void,
    budget: u64,
    consume: bool,
) -> *mut c_void {
    rs_out(|| gspill_iter_begin_res(sp, budget, consume))
}

pub(crate) fn gspill_iter_next_res(it: *mut c_void) -> Result<*const CSiftSaltedHT, SiftError> {
    let old = unsafe { sift_r3_mcxt_switch(gspill_iter_cxt_inner(it)) };
    let mut out: *const CSiftSaltedHT = ptr::null();
    let res = crate::guard::host_try(|eb| unsafe { gspill_iter_next_inner(it, &mut out, eb) });
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    Ok(out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_iter_next(it: *mut c_void) -> *const CSiftSaltedHT {
    rs_out(|| gspill_iter_next_res(it))
}

pub(crate) fn gspill_iter_end_res(it: *mut c_void) {
    let slot = unsafe { gspill_iter_owned_inner(it).cast::<OwnedSlot>() };
    unsafe {
        gspill_iter_close_inner(it);
        owned_drop(slot);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_iter_end(it: *mut c_void) {
    gspill_iter_end_res(it);
}

pub(crate) fn gspill_free_res(sp: *mut c_void) {
    let cxt = unsafe { gspill_cxt_inner(sp) };
    let slot = unsafe { gspill_owned_inner(sp).cast::<OwnedSlot>() };
    unsafe {
        gspill_close_inner(sp);
        owned_drop(slot);
        sift_r3_mcxt_delete(cxt);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gspill_free(sp: *mut c_void) {
    gspill_free_res(sp);
}
