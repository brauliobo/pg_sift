//! Pure-Rust host leaf wrappers replacing `src/host_pg/f2_storage_pg_hooks.c`
//! and `src/host_pg/f2_storage_pg_xform.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLT_NUMERIC};
use sift_abi::pg::NUMERICOID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::fsm_rt_release::release_inner;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftStructRead;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{struct_read_end_inner, struct_read_push_inner};
use crate::f2_fsm_manifest_ffi::mf_state::sift_mf_blk_add;
use crate::f2d_storage_ffi::abi::{CColDef, CExtent, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_col_meta_plan_put_page;
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta::sift_col_meta_upgrade_minor;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_row;
use crate::f2d_storage_ffi::part_preferred_ffi::sift_part_take_preferred_page;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_globals, stor_mcxt_alloc_zero, stor_rel_att,
    stor_rel_info,
};
use crate::r3_core_ffi::part_lock::sift_part_shard_stripe;
use crate::r3_f2_gp_ffi::du_pg::{res_to_status, unit_to_status};
use crate::r3_f2_gp_ffi::uniq_ffi::api::sift_uniq_shm_reserve;
use crate::r3_f2_gp_ffi::uniq_ffi::shm::sift_uniq_key_begin;
use crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_f2_unique_key_exact;
use crate::r3_f2_gp_ffi::uniq_ffi::{CItemPointerData, CUniqKey};

const INDEX_MAX_KEYS: usize = 32;
const RELKIND_INDEX: i32 = b'i' as i32;
const SIFT_L0_GC_SHARD_MASK: u32 = 255;

/* ---- Shared LWLock / DSM / XID / Uniq leaves (from f2_storage_pg_hooks.c) ---- */

pub unsafe fn sift_r3_uniq_tranche_new(name: *const c_char) -> c_int {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 0;
    r.p[0] = name.cast_mut().cast();
    unsafe { st_fast(2, &mut r) };
    r.i32s[2]
}

pub unsafe fn sift_r3_uniq_tranche_reg(tranche: c_int, name: *const c_char) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 1;
    r.i32s[2] = tranche;
    r.p[0] = name.cast_mut().cast();
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_uniq_lwlock_init(lock: *mut c_void, tranche: c_int) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = tranche;
    r.p[0] = lock;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_uniq_lwlock_acq(lock: *mut c_void, exclusive: bool) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = i32::from(exclusive);
    r.p[0] = lock;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_uniq_lwlock_rel(lock: *mut c_void) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.p[0] = lock;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_uniq_dsm_try(
    name: *const c_char,
    sz: usize,
    init_cb: unsafe extern "C" fn(*mut c_void),
) -> *mut c_void {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 3;
    r.p[0] = name.cast_mut().cast();
    r.p[1] = init_cb as *mut c_void;
    r.u64s[0] = sz as u64;
    unsafe { st_fast(2, &mut r) };
    r.p[2]
}

pub unsafe fn sift_r3_uniq_xid_runs(xid: u32) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 1;
    r.u32s[0] = xid;
    unsafe { st_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_r3_uniq_xid_is_current(xid: u32) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 0;
    r.u32s[0] = xid;
    unsafe { st_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_r3_uniq_cur_xid_try(out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 4;
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u32s[0] };
    }
    st
}

pub unsafe fn sift_r3_uniq_cur_subxid() -> u32 {
    unsafe { stor_globals().u32s[1] }
}

pub unsafe fn sift_r3_uniq_completions() -> u64 {
    unsafe { stor_globals().u64s[1] }
}

pub unsafe fn sift_r3_uniq_test_dsm_fail_owned() -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 5;
    unsafe { st_fast(2, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_uniq_gate_abort() {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 3;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_uniq_step_unlink() {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 4;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_uniq_phase_visit(which: c_int) {
    if which == 0 || which == 1 {
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 7;
        r.i32s[1] = 50 + which;
        unsafe { st_fast(2, &mut r) };
    }
}

pub unsafe fn sift_r3_uniq_key_exact(typid: u32, collation: u32) -> bool {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 2;
    r.u32s[0] = typid;
    r.u32s[1] = collation;
    unsafe { st_fast(2, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_uniq_lock_page_try(
    index: *mut c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 5;
    r.p[0] = index;
    r.u32s[0] = blk;
    unsafe { st_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_uniq_unlock_page(index: *mut c_void, blk: u32) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 0;
    r.p[0] = index;
    r.u32s[0] = blk;
    unsafe { st_fast(2, &mut r) };
}

#[cfg(feature = "testing")]
fn reserve_test_key(stripe: i32, n: u32, xid: u32) -> bool {
    let mut k = CUniqKey::default();
    let loc = CRelFileLocator {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 990001,
    };
    unsafe { sift_uniq_key_begin(&mut k, &loc, (stripe as u32) | (n << 8), 1) };
    k.fp64 = u64::from(n);
    let tid = CItemPointerData {
        bi_hi: 0,
        bi_lo: 0,
        ip_posid: 1,
    };
    unsafe { sift_uniq_shm_reserve(&k, xid, &tid) }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_uniq_shm_fill(stripe: i32, n: i32, xid: u32) -> i32 {
    let mut made = 0i32;
    while made < n && reserve_test_key(stripe, made as u32, xid) {
        made += 1;
    }
    made
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_uniq_shm_reserve_one(stripe: i32, xid: u32) -> bool {
    static NEXT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1 << 20);
    let id = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    reserve_test_key(stripe, id, xid)
}

/* ---- Xform / L0 group-commit / Uniq filter PG hooks (f2_storage_pg_xform.c) ---- */

pub unsafe fn sift_f2d_make_strinfo_bytes_try(
    data: *const u8,
    len: c_int,
    out_si: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = len;
    r.p[0] = data.cast_mut().cast();
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_si = r.p[2] };
    }
    st
}

pub unsafe fn sift_f2d_phase_stage_decode(which: c_int) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 7;
    r.i32s[1] = 40 + which.clamp(0, 3);
    unsafe { st_fast(2, &mut r) };
}

const SIFT_L0_GC_PAYLOAD_OFF: usize = 128;

#[repr(C)]
struct CL0GcReq {
    locator: CRelFileLocator,
    _pad0: u32,
    part_id: u64,
    shard_id: u16,
    _pad1: u16,
    expect_slab_blk: u32,
    expect_pd_blk: u32,
    _pad2: u32,
    rec: *const c_void,
    rec_bytes: u32,
    _pad3: u32,
    dels: *const c_void,
    ndels: u16,
    _pad4: [u16; 3],
}

#[repr(C)]
struct CL0GcSlotHdr {
    state: u32,
    next: u32,
    procno: i32,
    result: u32,
    out: u64,
    slab_bytes: u32,
    ndels: u16,
    shard_id: u16,
    locator: CRelFileLocator,
    _pad0: u32,
    part_id: u64,
    expect_slab_blk: u32,
    expect_pd_blk: u32,
}

const _: () = assert!(size_of::<CL0GcReq>() == 72);
const _: () = assert!(size_of::<CL0GcSlotHdr>() == 64);

pub unsafe fn sift_f2d_l0_gc_submit_try(
    gc: *mut c_void,
    req_ptr: *const c_void,
    apply: *const c_void,
    ctx: *mut c_void,
    res_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let req = unsafe { &*req_ptr.cast::<CL0GcReq>() };
    let dels_bytes = usize::from(req.ndels) * 16;
    let total = SIFT_L0_GC_PAYLOAD_OFF + (req.rec_bytes as usize) + dels_bytes;
    let mut buf = vec![0u8; total.max(SIFT_L0_GC_PAYLOAD_OFF)];
    let hdr = unsafe { &mut *buf.as_mut_ptr().cast::<CL0GcSlotHdr>() };
    hdr.procno = unsafe { crate::f2d_storage_ffi::stor_pg::stor_sift_globals().u32s[3] as i32 };
    hdr.slab_bytes = req.rec_bytes;
    hdr.ndels = req.ndels;
    hdr.shard_id = req.shard_id;
    hdr.locator = req.locator;
    hdr.part_id = req.part_id;
    hdr.expect_slab_blk = req.expect_slab_blk;
    hdr.expect_pd_blk = req.expect_pd_blk;
    if req.rec_bytes > 0 {
        unsafe {
            ptr::copy_nonoverlapping(
                req.rec.cast::<u8>(),
                buf.as_mut_ptr().add(SIFT_L0_GC_PAYLOAD_OFF),
                req.rec_bytes as usize,
            );
        }
    }
    if dels_bytes > 0 {
        unsafe {
            ptr::copy_nonoverlapping(
                req.dels.cast::<u8>(),
                buf.as_mut_ptr()
                    .add(SIFT_L0_GC_PAYLOAD_OFF + req.rec_bytes as usize),
                dels_bytes,
            );
        }
    }
    let stripe = unsafe {
        sift_part_shard_stripe(
            (&raw const req.locator).cast(),
            req.part_id,
            u32::from(req.shard_id) & SIFT_L0_GC_SHARD_MASK,
        )
    };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 9;
    r.u32s[0] = stripe;
    r.u64s[0] = total as u64;
    r.p[0] = gc;
    r.p[1] = buf.as_mut_ptr().cast();
    r.p[2] = apply.cast_mut();
    r.p[3] = ctx;
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        let out_hdr = unsafe { &*buf.as_ptr().cast::<CL0GcSlotHdr>() };
        unsafe { *res_out = out_hdr.result };
    }
    st
}

pub unsafe fn sift_f2d_part_stripe_lock(stripe: u32) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 1;
    r.u32s[0] = stripe;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_f2d_part_stripe_unlock(stripe: u32) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 0;
    r.u32s[0] = stripe;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_f2d_l0_io_release_one_try(
    io: *const c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 10;
    r.i32s[1] = 0;
    r.p[0] = io.cast_mut();
    r.u32s[0] = blk;
    unsafe { st_op(2, &mut r, err) }
}

pub unsafe fn sift_f2d_l0_pd_prev_try(
    io: *const c_void,
    blk: u32,
    prev_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 10;
    r.i32s[1] = 1;
    r.p[0] = io.cast_mut();
    r.u32s[0] = blk;
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *prev_out = r.u32s[1] };
    }
    st
}

pub unsafe fn sift_f2d_l0_slab_chain_rows_try(
    io: *const c_void,
    blk: u32,
    rows_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 10;
    r.i32s[1] = 2;
    r.p[0] = io.cast_mut();
    r.u32s[0] = blk;
    let st = unsafe { st_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *rows_out = r.u64s[0] };
    }
    st
}

#[repr(C)]
struct UniqFilterPgCtx {
    def: [*const CColDef; INDEX_MAX_KEYS],
    typid: [u32; INDEX_MAX_KEYS],
    collation: [u32; INDEX_MAX_KEYS],
    typlen: [i16; INDEX_MAX_KEYS],
    typbyval: [bool; INDEX_MAX_KEYS],
    fmgr_buf: *mut c_void,
}

#[repr(C)]
struct UniqFilterPgInfo {
    nkey_cols: c_int,
    nulls_not_distinct: bool,
    need_scratch: bool,
    leaf: [c_int; INDEX_MAX_KEYS],
    lanes: [c_int; INDEX_MAX_KEYS],
    is_numeric: [bool; INDEX_MAX_KEYS],
    pg_ctx: *mut c_void,
}

fn find_key_leaf(schema: &CSiftColSchema, attno: i16) -> c_int {
    for c in 0..schema.ncols as usize {
        let d = unsafe { &*schema.cols.add(c) };
        let empty_path = d.path.is_null() || unsafe { *(d.path.cast::<u8>()) } == 0;
        if d.attno == attno
            && empty_path
            && d.lane == 0
            && d.kind == SIFT_COLK_SCALAR
            && (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) == 0
        {
            return c as c_int;
        }
    }
    -1
}

pub unsafe fn sift_f2d_uniq_filter_pg_init_try(
    rel: *mut c_void,
    cx: *mut c_void,
    out_info: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let res = (|| -> Result<bool, SiftError> {
        let ri = unsafe { stor_rel_info(rel, ptr::null_mut()) };
        if ri.i32s[5] == 0 || ri.i32s[2] != RELKIND_INDEX {
            return Ok(false);
        }
        let nkeys = ri.i32s[4];
        if nkeys <= 0 || nkeys as usize > INDEX_MAX_KEYS {
            return Ok(false);
        }
        let schema_ptr =
            unsafe { crate::f2d_storage_ffi::stor_pg::compact_prune::sift_f2d_col_rel_schema(rel) };
        if schema_ptr.is_null() {
            return Ok(false);
        }
        let schema = unsafe { &*schema_ptr.cast::<CSiftColSchema>() };
        let pgc = unsafe { stor_mcxt_alloc_zero(cx, size_of::<UniqFilterPgCtx>())? }
            .cast::<UniqFilterPgCtx>();
        // Allocate FmgrInfo array (64 bytes max per FmgrInfo -> 128 bytes safety margin * nkeys)
        let fm = unsafe { stor_mcxt_alloc_zero(cx, (nkeys as usize) * 128)? };
        unsafe { (*pgc).fmgr_buf = fm };
        let info = unsafe { &mut *out_info.cast::<UniqFilterPgInfo>() };
        unsafe { ptr::write_bytes(info, 0, 1) };
        info.nkey_cols = nkeys;
        info.nulls_not_distinct = ri.i32s[6] != 0;
        let colls = ri.p[3].cast::<u32>();
        let mut ok = true;
        for k in 0..nkeys as usize {
            let ai = unsafe { stor_rel_att(rel, k as i32) };
            let typid = ai.u32s[0];
            let coll = unsafe { *colls.add(k) };
            let c = find_key_leaf(schema, (k as i16) + 1);
            if c < 0 || !unsafe { sift_f2_unique_key_exact(typid, coll) } {
                ok = false;
                break;
            }
            let d = unsafe { &*schema.cols.add(c as usize) };
            let nlanes = if d.lanes > 1 { i32::from(d.lanes) } else { 1 };
            if nlanes > 2 || c + nlanes > schema.ncols {
                ok = false;
                break;
            }
            let mut fr = SiftF2StorReq::default();
            fr.i32s[0] = 6;
            fr.i32s[1] = 6;
            fr.i32s[3] = k as i32;
            fr.u32s[0] = typid;
            fr.p[0] = fm;
            fr.p[1] = cx;
            unsafe { st_op_res(7, &mut fr)? };
            if fr.i32s[2] == 0 {
                ok = false;
                break;
            }
            info.leaf[k] = c;
            info.lanes[k] = nlanes;
            info.is_numeric[k] = d.r#type == SIFT_COLT_NUMERIC;
            unsafe {
                (*pgc).def[k] = schema.cols.add(c as usize);
                (*pgc).typid[k] = typid;
                (*pgc).typlen[k] = ai.i32s[2] as i16;
                (*pgc).typbyval[k] = ai.i32s[3] != 0;
                (*pgc).collation[k] = coll;
            }
            if ai.i32s[3] == 0 || typid == NUMERICOID {
                info.need_scratch = true;
            }
        }
        if ok {
            info.pg_ctx = pgc.cast();
            Ok(true)
        } else {
            Ok(false)
        }
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(ok) = v {
        unsafe { *ok_out = ok };
    }
    st
}

pub unsafe fn sift_f2d_uniq_filter_pg_hash_try(
    pg_ctx: *const c_void,
    k: c_int,
    vals: *const c_void,
    scratch: *mut c_void,
    hash_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pgc = unsafe { &*pg_ctx.cast::<UniqFilterPgCtx>() };
    let idx = k as usize;
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 7;
    r.i32s[2] = i32::from(pgc.typlen[idx]);
    r.i32s[3] = i32::from(pgc.typbyval[idx]);
    r.i32s[4] = k;
    r.u32s[0] = pgc.typid[idx];
    r.u32s[1] = pgc.collation[idx];
    r.p[0] = pgc.fmgr_buf;
    r.p[1] = pgc.def[idx].cast_mut().cast();
    r.p[2] = vals.cast_mut();
    r.p[3] = scratch;
    let st = unsafe { st_op(7, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *hash_out = r.u64s[0] };
    }
    st
}

#[allow(dead_code)]
fn _keep_cstr(_: &CStr) {}
