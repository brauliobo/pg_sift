use crate::f2::consts::RELKIND_INDEX;
use crate::f2::storage::abi::base::{CColDef, CRelFileLocator};
use crate::f2::storage::abi::consts::{INDEX_MAX_KEYS, SIFT_L0_GC_SHARD_MASK};
use crate::f2::storage::abi::structs::CSiftColSchema;
use crate::f2::storage::build::du::res_to_status;
#[cfg(feature = "testing")]
use crate::f2::storage::l0::uniq::api::sift_uniq_shm_reserve;
#[cfg(feature = "testing")]
use crate::f2::storage::l0::uniq::shm::sift_uniq_key_begin;
use crate::f2::storage::l0::uniq::unique::sift_f2_unique_key_exact;
#[cfg(feature = "testing")]
use crate::f2::storage::l0::uniq::{CItemPointerData, CUniqKey};
use crate::f2::storage::root::stor::{
    ColumnProjection, StorageAccess, StorageMetadata, StoreLayout, stor_globals,
    stor_mcxt_alloc_zero, stor_rel_att, stor_rel_info,
};
use crate::host::sift_part_shard_stripe;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLT_NUMERIC};
use sift_abi::pg::NUMERICOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
/* ---- Shared LWLock / DSM / XID / Uniq leaves (from f2_storage_pg_hooks.c) ---- */
pub unsafe fn sift_r3_uniq_tranche_new(name: *const c_char) -> c_int {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 5, store: name.cast_mut().cast());
    unsafe { r.inspect() };
    r.result_code
}
pub unsafe fn sift_r3_uniq_tranche_reg(tranche: c_int, name: *const c_char) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 5, mode: 1, result_code: tranche, store: name.cast_mut().cast());
    unsafe { r.inspect() };
}
pub fn sift_r3_uniq_lwlock_init(lock: *mut c_void, tranche: c_int) {
    let mut r = sift_pg_base::req!(StoreLayout; mode: tranche, store: lock.cast());
    unsafe { r.inspect() };
}
pub fn sift_r3_uniq_lwlock_acq(lock: *mut c_void, exclusive: bool) {
    let mut r =
        sift_pg_base::req!(StoreLayout; kind: 1, mode: i32::from(exclusive), store: lock.cast());
    unsafe { r.inspect() };
}
pub fn sift_r3_uniq_lwlock_rel(lock: *mut c_void) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 2, store: lock.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_uniq_dsm_try(
    name: *const c_char,
    sz: usize,
    init_cb: unsafe extern "C" fn(*mut c_void),
) -> *mut c_void {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 3, store: name.cast_mut().cast(), host: (init_cb as *const ()).cast_mut().cast(), value: sz as u64);
    unsafe { r.inspect() };
    r.schema
}
pub fn sift_r3_uniq_xid_runs(xid: u32) -> bool {
    let mut r = sift_pg_base::req!(StorageMetadata; kind: 5, mode: 1, oid: xid);
    unsafe { r.inspect() };
    r.mode != 0
}
pub unsafe fn sift_r3_uniq_xid_is_current(xid: u32) -> bool {
    let mut r = sift_pg_base::req!(StorageMetadata; kind: 5, oid: xid);
    unsafe { r.inspect() };
    r.mode != 0
}
pub unsafe fn sift_r3_uniq_cur_xid_try(out: &mut u32, err: &mut SiftErrBuf) -> SiftStatus {
    let mut r = sift_pg_base::req!(StorageAccess; kind: 4);
    let st = unsafe { r.open(err) };
    if st == SiftStatus::Ok {
        *out = r.oid;
    }
    st
}
pub unsafe fn sift_r3_uniq_cur_subxid() -> u32 {
    stor_globals().block
}
pub fn sift_r3_uniq_completions() -> u64 {
    stor_globals().size
}
pub unsafe fn sift_r3_uniq_test_dsm_fail_owned() -> bool {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 6, mode: 5);
    unsafe { r.inspect() };
    r.result_code != 0
}
pub fn sift_r3_uniq_gate_abort() {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 6, mode: 3);
    unsafe { r.inspect() };
}
pub fn sift_r3_uniq_step_unlink() {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 6, mode: 4);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_uniq_phase_visit(which: c_int) {
    if which == 0 || which == 1 {
        let mut r = sift_pg_base::req!(StoreLayout; kind: 7, mode: 50 + which);
        unsafe { r.inspect() };
    }
}
pub fn sift_r3_uniq_key_exact(typid: u32, collation: u32) -> bool {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 5, mode: 2, oid: typid, block: collation);
    unsafe { r.inspect() };
    r.result_code != 0
}
pub unsafe fn sift_r3_uniq_lock_page_try(
    index: *mut HostRel,
    blk: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        oid: blk,
        ..StorageAccess::new(5, 0, index.cast())
    };
    unsafe { r.open(err) }
}
pub unsafe fn sift_r3_uniq_unlock_page(index: *mut HostRel, blk: u32) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 6, store: index.cast(), oid: blk);
    unsafe { r.inspect() };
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
pub unsafe extern "C" fn sift_rs_test_uniq_shm_fill(stripe: i32, n: i32, xid: u32) -> i32 {
    let mut made = 0i32;
    while made < n && reserve_test_key(stripe, made as u32, xid) {
        made += 1;
    }
    made
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_uniq_shm_reserve_one(stripe: i32, xid: u32) -> bool {
    static NEXT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1 << 20);
    let id = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    reserve_test_key(stripe, id, xid)
}
/* ---- Xform / L0 group-commit / Uniq filter PG hooks (f2_storage_pg_xform.c) ---- */
pub unsafe fn sift_f2d_make_strinfo_bytes_try(
    data: *const u8,
    len: c_int,
    out_si: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess::new(8, len, data.cast_mut().cast());
    let st = unsafe { r.open(err) };
    if st == SiftStatus::Ok {
        *out_si = r.result;
    }
    st
}
pub unsafe fn sift_f2d_phase_stage_decode(which: c_int) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 7, mode: 40 + which.clamp(0, 3));
    unsafe { r.inspect() };
}
const SIFT_L0_GC_PAYLOAD_OFF: usize = 128;
#[repr(C)]
pub(crate) struct CL0GcReq {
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
pub(crate) unsafe fn sift_f2d_l0_gc_submit_try(
    gc: *mut c_void,
    req_ptr: *const CL0GcReq,
    apply: *const c_void,
    ctx: *mut c_void,
    res_out: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let req = &*req_ptr;
        let dels_bytes = usize::from(req.ndels) * 16;
        let total = SIFT_L0_GC_PAYLOAD_OFF + (req.rec_bytes as usize) + dels_bytes;
        let mut buf = vec![0u8; total.max(SIFT_L0_GC_PAYLOAD_OFF)];
        let hdr = &mut *buf.as_mut_ptr().cast::<CL0GcSlotHdr>();
        hdr.procno = crate::f2::storage::root::stor::stor_sift_globals().xid as i32;
        hdr.slab_bytes = req.rec_bytes;
        hdr.ndels = req.ndels;
        hdr.shard_id = req.shard_id;
        hdr.locator = req.locator;
        hdr.part_id = req.part_id;
        hdr.expect_slab_blk = req.expect_slab_blk;
        hdr.expect_pd_blk = req.expect_pd_blk;
        if req.rec_bytes > 0 {
            {
                sift_pg_base::guard::copy_opt(
                    req.rec.cast::<u8>(),
                    buf.as_mut_ptr().add(SIFT_L0_GC_PAYLOAD_OFF),
                    req.rec_bytes as usize,
                );
            }
        }
        if dels_bytes > 0 {
            {
                sift_pg_base::guard::copy_opt(
                    req.dels.cast::<u8>(),
                    buf.as_mut_ptr()
                        .add(SIFT_L0_GC_PAYLOAD_OFF + req.rec_bytes as usize),
                    dels_bytes,
                );
            }
        }
        let stripe = {
            sift_part_shard_stripe(
                (&raw const req.locator),
                req.part_id,
                u32::from(req.shard_id) & SIFT_L0_GC_SHARD_MASK as u32,
            )
        };
        let mut r = StorageAccess {
            context: (buf.as_mut_ptr()).cast(),
            result: apply.cast_mut().cast(),
            source: ctx.cast(),
            ..StorageAccess::new(9, 0, gc.cast())
        };
        r.oid = stripe;
        r.value = total as u64;
        { r.open_result() }?;
        let out_hdr = &*buf.as_ptr().cast::<CL0GcSlotHdr>();
        *res_out = out_hdr.result;
        Ok(())
    }
}
pub unsafe fn sift_f2d_part_stripe_lock(stripe: u32) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 4, mode: 1, oid: stripe);
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2d_part_stripe_unlock(stripe: u32) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 4, oid: stripe);
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2d_l0_io_release_one_try(
    io: *const c_void,
    blk: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        oid: blk,
        ..StorageAccess::new(10, 0, io.cast_mut().cast())
    };
    unsafe { r.open(err) }
}
pub unsafe fn sift_f2d_l0_pd_prev_try(
    io: *const c_void,
    blk: u32,
    prev_out: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = StorageAccess {
            oid: blk,
            ..StorageAccess::new(10, 1, io.cast_mut().cast())
        };
        { r.open_result() }?;
        *prev_out = r.block;
        Ok(())
    }
}
pub unsafe fn sift_f2d_l0_slab_chain_rows_try(
    io: *const c_void,
    blk: u32,
    rows_out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = StorageAccess {
            oid: blk,
            ..StorageAccess::new(10, 2, io.cast_mut().cast())
        };
        { r.open_result() }?;
        *rows_out = r.value;
        Ok(())
    }
}
#[repr(C)]
pub(crate) struct UniqFilterPgCtx {
    def: [*const CColDef; INDEX_MAX_KEYS],
    typid: [u32; INDEX_MAX_KEYS],
    collation: [u32; INDEX_MAX_KEYS],
    typlen: [i16; INDEX_MAX_KEYS],
    typbyval: [bool; INDEX_MAX_KEYS],
    fmgr_buf: *mut c_void,
}
#[repr(C)]
pub(crate) struct UniqFilterPgInfo {
    nkey_cols: c_int,
    nulls_not_distinct: bool,
    need_scratch: bool,
    leaf: [c_int; INDEX_MAX_KEYS],
    lanes: [c_int; INDEX_MAX_KEYS],
    is_numeric: [bool; INDEX_MAX_KEYS],
    pg_ctx: *mut c_void,
}
fn find_key_leaf(schema: &CSiftColSchema, attno: i16) -> c_int {
    for (c, d) in
        unsafe { sift_pg_base::guard::opt_slice(schema.cols, schema.ncols.max(0) as usize) }
            .iter()
            .enumerate()
    {
        let empty_path = d.path.is_null() || unsafe { *(d.path.cast::<u8>()) } == 0;
        if d.attno == attno
            && empty_path
            && d.lane == 0
            && d.kind == SIFT_COLK_SCALAR
            && (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED)) == 0
        {
            return c as i32;
        }
    }
    -1
}
pub(crate) unsafe fn sift_f2d_uniq_filter_pg_init_try(
    rel: *mut HostRel,
    cx: *mut sift_abi::HostMemCtx,
    out_info: *mut UniqFilterPgInfo,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        let res = (|| -> Result<bool, SiftError> {
            let ri = stor_rel_info(rel, ptr::null_mut());
            if ri.ordinal == 0 || ri.result_code != RELKIND_INDEX {
                return Ok(false);
            }
            let nkeys = ri.detail;
            if nkeys <= 0 || nkeys as usize > INDEX_MAX_KEYS {
                return Ok(false);
            }
            let schema_ptr =
                crate::f2::storage::root::stor::compact_prune::sift_f2d_col_rel_schema(rel);
            if schema_ptr.is_null() {
                return Ok(false);
            }
            let schema = &*schema_ptr;
            let pgc = { stor_mcxt_alloc_zero(cx, size_of::<UniqFilterPgCtx>())? }
                .cast::<UniqFilterPgCtx>();
            let fm = stor_mcxt_alloc_zero(cx, (nkeys as usize) * 128)?;
            (*pgc).fmgr_buf = fm;
            let info = &mut *out_info;
            *info = sift_pg_base::zero::FromZeros::new_zeroed();
            info.nkey_cols = nkeys;
            info.nulls_not_distinct = ri.width != 0;
            let colls = ri.snapshot.cast::<u32>();
            let mut ok = true;
            for k in 0..nkeys as usize {
                let ai = stor_rel_att(rel, k as i32);
                let typid = ai.oid;
                let coll = *colls.add(k);
                let c = find_key_leaf(schema, (k as i16) + 1);
                if c < 0 || !{ sift_f2_unique_key_exact(typid, coll) } {
                    ok = false;
                    break;
                }
                let d = &*schema.cols.add(c as usize);
                let nlanes = if d.lanes > 1 { i32::from(d.lanes) } else { 1 };
                if nlanes > 2 || c + nlanes > schema.ncols {
                    ok = false;
                    break;
                }
                let mut fr = sift_pg_base::req!(ColumnProjection; kind: 6, mode: 6);
                fr.count = k as i32;
                fr.oid = typid;
                fr.relation = fm.cast();
                fr.index = cx.cast();
                fr.project_result()?;
                if fr.result_code == 0 {
                    ok = false;
                    break;
                }
                info.leaf[k] = c;
                info.lanes[k] = nlanes;
                info.is_numeric[k] = d.r#type == SIFT_COLT_NUMERIC;
                {
                    (*pgc).def[k] = schema.cols.add(c as usize);
                    (*pgc).typid[k] = typid;
                    (*pgc).typlen[k] = ai.result_code as i16;
                    (*pgc).typbyval[k] = ai.count != 0;
                    (*pgc).collation[k] = coll;
                }
                if ai.count == 0 || typid == NUMERICOID {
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
        let (v, st) = res_to_status(res, err);
        if let Some(ok) = v {
            *ok_out = ok;
        }
        st
    }
}
pub(crate) unsafe fn sift_f2d_uniq_filter_pg_hash_try(
    pg_ctx: *const UniqFilterPgCtx,
    k: c_int,
    vals: *const c_void,
    scratch: *mut sift_abi::HostMemCtx,
    hash_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pgc = &*pg_ctx;
        let idx = k as usize;
        let mut r = ColumnProjection {
            result_code: i32::from(pgc.typlen[idx]),
            count: i32::from(pgc.typbyval[idx]),
            detail: k,
            oid: pgc.typid[idx],
            block: pgc.collation[idx],
            index: (pgc.def[idx].cast_mut()).cast(),
            predicate: vals.cast_mut().cast(),
            context: scratch.cast(),
            ..ColumnProjection::new(6, 7, pgc.fmgr_buf.cast())
        };
        let st = r.project(err);
        if st == SiftStatus::Ok {
            *hash_out = r.value;
        }
        st
    }
}
sift_pg_base::from_zeros!(UniqFilterPgInfo);
