use crate::f2::consts::RELKIND_INDEX;
use crate::f2::storage::abi::base::{CColDef, CRelFileLocator};
use crate::f2::storage::abi::consts::{INDEX_MAX_KEYS, SIFT_L0_GC_SHARD_MASK};
use crate::f2::storage::abi::structs::CSiftColSchema;
#[cfg(feature = "testing")]
use crate::f2::storage::l0::uniq::shm::uniq_shm_reserve;
#[cfg(feature = "testing")]
use crate::f2::storage::l0::uniq::{CItemPointerData, CUniqKey};
use crate::f2::storage::root::stor::{ColumnProjection, StorageAccess, StoreLayout, stor_mcxt_alloc_zero};
use crate::host::sift_part_shard_stripe;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_abi::HostRel;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLT_NUMERIC};
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
#[cfg(feature = "testing")]
use sift_pg_base::pg::frame::global as pg_global;
/* ---- Shared LWLock / DSM / XID / Uniq leaves (from f2_storage_pg_hooks.c) ---- */
pub fn sift_r3_uniq_test_dsm_fail_owned() -> bool {
    unsafe { StoreLayout::run(6, 5).result_code != 0 }
}
pub fn sift_r3_uniq_gate_abort() {
    unsafe { StoreLayout::run(6, 3) };
}
pub fn sift_r3_uniq_step_unlink() {
    unsafe { StoreLayout::run(6, 4) };
}
pub fn sift_r3_uniq_phase_visit(which: c_int) {
    if which == 0 || which == 1 {
        unsafe { StoreLayout::run(7, 50 + which) };
    }
}
pub fn sift_r3_uniq_key_exact(typid: u32, collation: u32) -> bool {
    let mut r = StoreLayout { kind: 5, mode: 2, oid: typid, block: collation, ..Default::default() };
    unsafe { r.inspect() };
    r.result_code != 0
}
#[cfg(feature = "testing")]
fn reserve_test_key(stripe: i32, n: u32, xid: u32) -> bool {
    let loc = CRelFileLocator { spc_oid: 1, db_oid: 2, rel_number: 990001 };
    let mut k = CUniqKey::new(loc, (stripe as u32) | (n << 8));
    k.fp64 = u64::from(n);
    let tid = CItemPointerData { bi_hi: 0, bi_lo: 0, ip_posid: 1 };
    // SAFETY: the test calls it from a session, outside of any other call.
    unsafe {
        pg_global::result_out(false, |out| {
            *out = uniq_shm_reserve(&k, xid, tid)?;
            Ok(())
        })
    }
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_uniq_shm_fill(stripe: i32, n: i32, xid: u32) -> i32 {
    (0..n).take_while(|&made| reserve_test_key(stripe, made as u32, xid)).count() as i32
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_uniq_shm_reserve_one(stripe: i32, xid: u32) -> bool {
    static NEXT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1 << 20);
    let id = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    reserve_test_key(stripe, id, xid)
}
/* ---- Xform / L0 group-commit / Uniq filter PG hooks (f2_storage_pg_xform.c) ---- */
pub unsafe fn sift_f2d_make_strinfo_bytes_try(data: *const u8, len: c_int) -> Result<*mut c_void, SiftError> {
    let mut r = StorageAccess::new(8, len, data);
    unsafe { r.open_result()? };
    Ok(r.result)
}
const SIFT_L0_GC_PAYLOAD_OFF: usize = 128;
pub(crate) struct CL0GcReq {
    locator: CRelFileLocator,
    shard_id: u16,
    part_id: u64,
    expect_slab_blk: u32,
    rec_bytes: u32,
    rec: *const c_void,
}
impl CL0GcReq {
    pub(crate) fn new(
        locator: CRelFileLocator,
        part_id: u64,
        shard_id: u16,
        expect_slab_blk: u32,
        rec: *const c_void,
        rec_bytes: u32,
    ) -> Self {
        Self { locator, shard_id, part_id, expect_slab_blk, rec_bytes, rec }
    }
}
#[repr(C)]
struct CL0GcSlotHdr {
    state: u32,
    next: u32,
    procno: i32,
    result: u32,
    out: u64,
    slab_bytes: u32,
    shard_id: u16,
    _pad: u16,
    locator: CRelFileLocator,
    _pad0: u32,
    part_id: u64,
    expect_slab_blk: u32,
    _pad1: u32,
}
const _: () = assert!(size_of::<CL0GcSlotHdr>() == 64);
pub(crate) unsafe fn sift_f2d_l0_gc_submit_try(
    gc: *mut c_void,
    req: &CL0GcReq,
    apply: *const c_void,
    ctx: *mut c_void,
) -> Result<u32, SiftError> {
    unsafe {
        let total = SIFT_L0_GC_PAYLOAD_OFF + (req.rec_bytes as usize);
        let mut buf = vec![0u64; total.div_ceil(8)];
        let buf_bytes = buf.as_mut_ptr().cast::<u8>();
        let hdr = &mut *buf.as_mut_ptr().cast::<CL0GcSlotHdr>();
        hdr.procno = crate::f2::storage::root::stor::stor_sift_globals().xid as i32;
        hdr.slab_bytes = req.rec_bytes;
        hdr.shard_id = req.shard_id;
        hdr.locator = req.locator;
        hdr.part_id = req.part_id;
        hdr.expect_slab_blk = req.expect_slab_blk;
        if req.rec_bytes > 0 {
            {
                sift_pg_base::guard::copy_opt(
                    req.rec.cast::<u8>(),
                    buf_bytes.add(SIFT_L0_GC_PAYLOAD_OFF),
                    req.rec_bytes as usize,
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
            context: buf_bytes.cast(),
            result: crate::host::input_ptr(apply),
            source: ctx.cast(),
            ..StorageAccess::new(9, 0, gc)
        };
        r.oid = stripe;
        r.value = total as u64;
        { r.open_result() }?;
        let out_hdr = &*buf.as_ptr().cast::<CL0GcSlotHdr>();
        Ok(out_hdr.result)
    }
}
pub unsafe fn sift_f2d_part_stripe_lock(stripe: u32) {
    let mut r = StoreLayout { kind: 4, mode: 1, oid: stripe, ..Default::default() };
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2d_part_stripe_unlock(stripe: u32) {
    let mut r = StoreLayout { kind: 4, oid: stripe, ..Default::default() };
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2d_l0_slab_chain_rows_try(
    io: *const c_void,
    blk: u32,
    rows_out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut r = StorageAccess { oid: blk, ..StorageAccess::new(10, 1, io) };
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
    for (c, d) in schema.cols().iter().enumerate() {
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
) -> Result<bool, SiftError> {
    unsafe {
        let index = &*rel;
        let Some(info_pg) = index.index().filter(|i| i.unique && i32::from(index.kind()) == RELKIND_INDEX) else {
            return Ok(false);
        };
        let nkeys = info_pg.keys as i32;
        if nkeys <= 0 || info_pg.keys > INDEX_MAX_KEYS {
            return Ok(false);
        }
        let schema_ptr = crate::f2::storage::root::stor::compact_prune::sift_f2d_col_rel_schema(&*rel);
        if schema_ptr.is_null() {
            return Ok(false);
        }
        let schema = &*schema_ptr;
        let pgc = stor_mcxt_alloc_zero(cx, size_of::<UniqFilterPgCtx>())?.cast::<UniqFilterPgCtx>();
        let fm = stor_mcxt_alloc_zero(cx, (nkeys as usize) * 128)?;
        (*pgc).fmgr_buf = fm;
        let info = &mut *out_info;
        *info = sift_pg_base::zero::FromZeros::new_zeroed();
        info.nkey_cols = nkeys;
        info.nulls_not_distinct = info_pg.nulls_not_distinct;
        let mut ok = true;
        for k in 0..nkeys as usize {
            let (Some(col), Some(key)) = (index.column(k), index.index_key(k)) else {
                ok = false;
                break;
            };
            let (typid, coll) = (col.type_id, key.collation);
            let c = find_key_leaf(schema, (k as i16) + 1);
            if c < 0 || !sift_r3_uniq_key_exact(typid, coll) {
                ok = false;
                break;
            }
            let d = &schema.cols()[c as usize];
            let nlanes = if d.lanes > 1 { i32::from(d.lanes) } else { 1 };
            if nlanes > 2 || c + nlanes > schema.ncols_raw() {
                ok = false;
                break;
            }
            let mut fr =
                ColumnProjection { count: k as i32, oid: typid, index: cx.cast(), ..ColumnProjection::new(6, 6, fm) };
            fr.project_result()?;
            if fr.result_code == 0 {
                ok = false;
                break;
            }
            info.leaf[k] = c;
            info.lanes[k] = nlanes;
            info.is_numeric[k] = d.r#type == SIFT_COLT_NUMERIC;
            (*pgc).def[k] = schema.cols_ptr().add(c as usize);
            (*pgc).typid[k] = typid;
            (*pgc).typlen[k] = col.len;
            (*pgc).typbyval[k] = col.by_value;
            (*pgc).collation[k] = coll;
            if !col.by_value || typid == NUMERICOID {
                info.need_scratch = true;
            }
        }
        if ok {
            info.pg_ctx = pgc.cast();
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
pub(crate) unsafe fn sift_f2d_uniq_filter_pg_hash_try(
    pg_ctx: *const UniqFilterPgCtx,
    k: c_int,
    vals: *const c_void,
    scratch: *mut sift_abi::HostMemCtx,
) -> Result<u64, SiftError> {
    unsafe {
        let pgc = &*pg_ctx;
        let idx = k as usize;
        let mut r = ColumnProjection {
            result_code: i32::from(pgc.typlen[idx]),
            count: i32::from(pgc.typbyval[idx]),
            detail: k,
            oid: pgc.typid[idx],
            block: pgc.collation[idx],
            index: crate::host::input_ptr(pgc.def[idx]),
            predicate: crate::host::input_ptr(vals),
            context: scratch.cast(),
            ..ColumnProjection::new(6, 7, pgc.fmgr_buf)
        };
        r.project_result()?;
        Ok(r.value)
    }
}
sift_pg_base::from_zeros!(UniqFilterPgInfo);
