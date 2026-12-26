//! Part 1 throwing leaf op dispatcher (Misc / Runtime / Horizon / Check, OP 110..143).

//! runtime, IO, writer, stream-reader, parbuild, and init orchestration in Rust.

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_syms::{
    CErrorDataHead, CSiftCheck, CSiftOwnerSql, DefineCustomBoolVariable, FreeErrorData,
    INT8ARRAYOID, LWLockInitialize, MemoryContextDelete, SIFT_CHECK_WHOLE, SPI_OK_SELECT,
    sift_catalog, sift_pg_tranche_new, sift_pg_tranche_register,
};
use super::{
    ERRCODE_NULL_NOT_ALLOWED, OP_CAT_PRIME, OP_CHECK_DISPATCH_REL, OP_CHECK_ONE_EXEC,
    OP_CHECK_PUT_PROB, OP_CHECK_RETHROW, OP_CHECK_SUBXACT, OP_COLL_PROBE, OP_DEPEND_BEGIN,
    OP_DEPEND_END, OP_DEPEND_NEXT, OP_EXTEND_BY_BATCH, OP_FSM_REUSE_LOG, OP_FSM_REUSE_REDO,
    OP_HORIZON_COMPUTE, OP_HORIZON_REM, OP_LOCK_REL_EXT, OP_LOG_PAGES, OP_LWLOCK_ACQ_MODE,
    OP_MC_SUBMIT, OP_OWNER_SQL, OP_PAR_BARRIER_AW, OP_PAR_CV_SLEEP, OP_PAR_WAIT_FIN,
    OP_PART_APPENDS, OP_PART_LOCK_ACQ, OP_PART_STRIPES, OP_READS_CALL_MET, OP_READS_META_UPD,
    OP_SCOPE_REFRESH_OWNER, OP_SUBXACT_WARN_FREE, OP_VAC_LOCK_SHARE, OP_WAIT_LATCH,
    OP_WAL_CONFLICT, SiftCrtLeafArgs, leaf_sub, leaf_sub_shift, set_pg_err, sift_crt_leaf_op,
    sift_crt_leaf_query,
};
use crate::sys::csys::shm_dsmreg::sift_rs_dsm_try;

use crate::abi::consts::{SIFT_PART_APPEND_SLOTS, SIFT_PART_LOCK_STRIPES};

#[repr(C)]
struct CSiftXlStructReuse {
    locator: crate::abi::pg_types::CRelFileLocator,
    blocks: [u32; 64],
}
#[inline]
unsafe fn leaf(op: u32, a: &mut SiftCrtLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_crt_leaf_op(op, a, err) }
}
trait CastPtrExt {
    fn cast_ptr<T>(self) -> *mut T;
}
impl CastPtrExt for u64 {
    #[inline]
    fn cast_ptr<T>(self) -> *mut T {
        self as usize as *mut T
    }
}

std::thread_local! {
    static PART_STRIPES_SHM: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static PART_APPENDS_SHM: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}
unsafe extern "C" fn part_stripes_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let base = (((ptr as usize) + 127) & !127) as *mut u8;
        let tranche = sift_pg_tranche_new(c"sift_part_lock".as_ptr());
        for i in 0..SIFT_PART_LOCK_STRIPES {
            super::leaf_q_ext::dispatch_q_part2(
                super::Q_SHM_COMB_QINIT,
                base.add(i * 128).cast(),
                ptr::null(),
                i64::from(tranche),
            );
        }
    }
}
unsafe extern "C" fn part_appends_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let base = (((ptr as usize) + 127) & !127) as *mut u8;
        ptr::write_bytes(base, 0, SIFT_PART_APPEND_SLOTS * 128);
    }
}

pub(crate) unsafe fn dispatch_op_rt(
    op: u32,
    a: &mut SiftCrtLeafArgs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates runtime leaf ops under `SIFT_HOST_TRY`.
    unsafe {
        match op {
            // ---- Misc / Runtime / Horizon / Extlock / Check ----
            OP_WAIT_LATCH => leaf(110, a, err),
            OP_COLL_PROBE => leaf(111, a, err),
            OP_WAL_CONFLICT => leaf(113, a, err),
            OP_LOG_PAGES => leaf(114, a, err),
            OP_FSM_REUSE_LOG => {
                let n = (a.u[0] as usize).min(64);
                if n == 0 {
                    return SiftStatus::Ok;
                }
                let mut rel_info = [0u32; 5];
                sift_crt_leaf_query(54, a.p[0], rel_info.as_mut_ptr().cast(), 0);
                let mut rec = CSiftXlStructReuse {
                    locator: crate::abi::pg_types::CRelFileLocator {
                        spc_oid: rel_info[1],
                        db_oid: rel_info[2],
                        rel_number: rel_info[3],
                    },
                    blocks: [0; 64],
                };
                let exts = core::slice::from_raw_parts(
                    a.p[1].cast::<sift_f2_fsm::wire::SiftFsmExtent>(),
                    n,
                );
                for (dst, ext) in rec.blocks.iter_mut().zip(exts.iter()) {
                    *dst = ext.start;
                }
                let mut wa = SiftCrtLeafArgs::default();
                wa.p[0] = a.p[0];
                wa.p[1] = (&raw const rec).cast_mut().cast();
                wa.u[0] = (core::mem::offset_of!(CSiftXlStructReuse, blocks) + n * 4) as u64;
                leaf_sub(225, 0, &mut wa, err)
            }
            OP_FSM_REUSE_REDO => {
                let mut ra = SiftCrtLeafArgs::default();
                ra.p[0] = a.p[0];
                st_try!(leaf_sub(225, 4, &mut ra, err));
                let len = ra.u[0] as usize;
                let header = core::mem::offset_of!(CSiftXlStructReuse, blocks);
                if len <= header
                    || len > core::mem::size_of::<CSiftXlStructReuse>()
                    || (len - header) % 4 != 0
                {
                    let mut pa = SiftCrtLeafArgs::default();
                    pa.u[0] = ra.u[0];
                    return leaf_sub(225, 2, &mut pa, err);
                }
                if ra.ret == 0 {
                    return SiftStatus::Ok;
                }
                let mut rec = core::mem::MaybeUninit::<CSiftXlStructReuse>::zeroed();
                ptr::copy_nonoverlapping(ra.p[1].cast::<u8>(), rec.as_mut_ptr().cast::<u8>(), len);
                let rec = rec.assume_init();
                let count = (len - header) / 4;
                for &blk in &rec.blocks[..count] {
                    let mut ba = SiftCrtLeafArgs::default();
                    ba.p[0] = (&raw const rec.locator).cast_mut().cast();
                    ba.u[0] = u64::from(blk);
                    st_try!(leaf_sub(225, 1, &mut ba, err));
                }
                SiftStatus::Ok
            }
            OP_DEPEND_BEGIN => leaf_sub(117, 0, a, err),
            OP_DEPEND_NEXT => leaf_sub(117, 1, a, err),
            OP_DEPEND_END => leaf_sub(117, 2, a, err),
            OP_OWNER_SQL => leaf_sub(120, 0, a, err),
            OP_SCOPE_REFRESH_OWNER => {
                let fc = a.p[0];
                if sift_crt_leaf_query(340, fc, ptr::null(), 100) != 0 {
                    return set_pg_err(
                        err,
                        ERRCODE_NULL_NOT_ALLOWED,
                        "scope follow record must not be null",
                        None,
                        None,
                    );
                }
                let arg0 = sift_crt_leaf_query(340, fc, ptr::null(), 0);
                let mut ga = SiftCrtLeafArgs::default();
                ga.i[0] = 1;
                ga.u[0] = arg0;
                st_try!(leaf(120, &mut ga, err));
                let pairs_oid = if ga.u[1] != 0 { 0u32 } else { ga.ret as u32 };
                let mut ma = SiftCrtLeafArgs::default();
                ma.i[0] = 0; // sift_rel_must_exist
                ma.u[0] = u64::from(pairs_oid);
                st_try!(leaf(201, &mut ma, err));
                let verified_oid = ma.ret as u32;
                let t0 = sift_crt_leaf_query(340, fc, ptr::null(), 300) as u32;
                let types = [t0, INT8ARRAYOID, INT8ARRAYOID];
                let n1 = sift_crt_leaf_query(340, fc, ptr::null(), 101) != 0;
                let n2 = sift_crt_leaf_query(340, fc, ptr::null(), 102) != 0;
                let values = [
                    arg0 as usize,
                    if n1 {
                        0
                    } else {
                        sift_crt_leaf_query(340, fc, ptr::null(), 1) as usize
                    },
                    if n2 {
                        0
                    } else {
                        sift_crt_leaf_query(340, fc, ptr::null(), 2) as usize
                    },
                ];
                let nulls = [
                    b' ' as c_char,
                    if n1 { b'n' } else { b' ' } as c_char,
                    if n2 { b'n' } else { b' ' } as c_char,
                ];
                let q = CSiftOwnerSql {
                    sql: c"SELECT sift._scope_refresh_for($1, $2, $3)".as_ptr(),
                    nargs: 3,
                    types: types.as_ptr(),
                    values: values.as_ptr(),
                    nulls: nulls.as_ptr(),
                    read_only: false,
                    limit: 0,
                    expect: SPI_OK_SELECT,
                    rows: None,
                    out: ptr::null_mut(),
                };
                let prev = crate::sys::crt::small_pg::sift_rs_r3_follow_set_refreshing(true);
                let mut oa = SiftCrtLeafArgs::default();
                oa.i[0] = 0;
                oa.p[0] = (&raw const q).cast_mut().cast();
                oa.u[0] = u64::from(verified_oid);
                let st = leaf(120, &mut oa, err);
                let _ = crate::sys::crt::small_pg::sift_rs_r3_follow_set_refreshing(prev);
                st
            }
            OP_MC_SUBMIT => {
                // `a.p = [arena, queue, adapter, req]`, `a.u[0] = used`.
                // Calls `sift_comb_submit` directly in Rust (`shm_host.rs`)!
                let ops = crate::sys::shm::shm_combiner::CCombOps {
                    same_group: mc_same_group,
                    apply: mc_apply_batch,
                    max_batch: 64,
                    gather_spins: 0,
                    apply_unlocked: false,
                };
                super::shm_host::sift_comb_submit(
                    a.p[0].cast(),
                    a.p[1],
                    &ops,
                    a.p[2],
                    a.p[3].cast(),
                    a.u[0] as usize,
                );
                SiftStatus::Ok
            }
            OP_PART_STRIPES | OP_PART_APPENDS => {
                let is_stripes = op == OP_PART_STRIPES;
                let cur = if is_stripes {
                    PART_STRIPES_SHM.with(Cell::get)
                } else {
                    PART_APPENDS_SHM.with(Cell::get)
                };
                if !cur.is_null() {
                    a.ret = cur as usize as u64;
                    return SiftStatus::Ok;
                }
                let mut raw = ptr::null_mut();
                let (name, size, init_fn): (*const c_char, usize, super::pg_syms::SiftDsmInitFn) =
                    if is_stripes {
                        (
                            c"sift_part_lock".as_ptr(),
                            SIFT_PART_LOCK_STRIPES * 128 + 128,
                            part_stripes_init,
                        )
                    } else {
                        (
                            c"sift_part_appends".as_ptr(),
                            SIFT_PART_APPEND_SLOTS * 128 + 128,
                            part_appends_init,
                        )
                    };
                st_try!(sift_rs_dsm_try(name, size, init_fn, true, 0, &mut raw, err));
                let aligned = (((raw as usize) + 127) & !127) as *mut c_void;
                if is_stripes {
                    PART_STRIPES_SHM.with(|c| c.set(aligned));
                    sift_pg_tranche_register(c_int::from(*aligned.cast::<u16>()), name);
                } else {
                    PART_APPENDS_SHM.with(|c| c.set(aligned));
                }
                a.ret = aligned as usize as u64;
                SiftStatus::Ok
            }
            OP_LWLOCK_ACQ_MODE => leaf_sub_shift(125, 0, a, err),
            OP_VAC_LOCK_SHARE => leaf_sub(125, 1, a, err),
            OP_LOCK_REL_EXT => leaf_sub(125, 2, a, err),
            OP_CAT_PRIME => leaf_sub(125, 3, a, err),
            OP_PAR_BARRIER_AW => leaf_sub(125, 4, a, err),
            OP_PAR_CV_SLEEP => leaf_sub(125, 5, a, err),
            OP_PAR_WAIT_FIN => leaf_sub(125, 6, a, err),
            OP_CHECK_RETHROW => leaf_sub(125, 7, a, err),
            OP_PART_LOCK_ACQ => {
                let kind = a.i[0];
                let mode = a.i[1];
                a.i[0] = 8;
                a.i[1] = kind;
                a.i[2] = mode;
                leaf(125, a, err)
            }
            OP_READS_CALL_MET => leaf(127, a, err),
            OP_READS_META_UPD => {
                a.u[0] = 33;
                leaf(128, a, err)
            }
            OP_HORIZON_REM => leaf_sub(129, 0, a, err),
            OP_HORIZON_COMPUTE => leaf_sub(129, 1, a, err),
            OP_EXTEND_BY_BATCH => leaf(136, a, err),
            OP_CHECK_SUBXACT => {
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = a.p[0];
                sa.p[1] = a.p[1];
                sa.p[2] = a.p[2];
                sa.u[0] = 32;
                st_try!(leaf(72, &mut sa, err));
                a.p[3] = sa.p[3];
                a.i[0] = sa.ret as i64;
                SiftStatus::Ok
            }
            OP_CHECK_PUT_PROB => {
                let ck = &*a.p[0].cast::<CSiftCheck>();
                let ed = &*a.p[1].cast::<CErrorDataHead>();
                let seg = a.u[0];
                let d2: u64;
                let mut t1 = SiftCrtLeafArgs::default();
                t1.i[0] = 0;
                t1.p[0] = ed.message.cast();
                st_try!(leaf(25, &mut t1, err));
                let mut d3 = 0u64;
                if !ed.detail.is_null() {
                    let mut t2 = SiftCrtLeafArgs::default();
                    t2.i[0] = 0;
                    t2.p[0] = ed.detail.cast();
                    st_try!(leaf(25, &mut t2, err));
                    d3 = t2.ret;
                }
                d2 = t1.ret;
                let vals: [usize; 4] = [ck.relid as usize, seg as usize, d2 as usize, d3 as usize];
                let nulls = [false, seg == SIFT_CHECK_WHOLE, false, ed.detail.is_null()];
                let st = super::crt_put_srf_row(ck.rows, &vals, &nulls, err);
                FreeErrorData(a.p[1]);
                st
            }
            OP_CHECK_DISPATCH_REL => {
                let ck = a.p[0];
                let relid = a.u[0] as u32;
                let heapall = a.u[1] != 0;
                let am = super::leaf_q_ext::relid_relam(relid);
                let cat = &*sift_catalog();
                let sub = if am == cat.tbl_am {
                    0
                } else if super::pg_syms::sift_am_oid_is_derived(am) {
                    1
                } else if am == cat.col_am {
                    2
                } else {
                    3
                };
                let mut da = SiftCrtLeafArgs::default();
                da.i[0] = sub;
                da.p[0] = ck;
                da.u[0] = u64::from(relid);
                da.u[1] = u64::from(heapall);
                leaf(141, &mut da, err)
            }
            OP_CHECK_ONE_EXEC => {
                let (fc, relid, heapall, max_problems) =
                    (a.p[0], a.u[0] as u32, a.u[1] != 0, a.i[0] as c_int);
                let mut sa = SiftCrtLeafArgs::default();
                sa.p[0] = fc;
                st_try!(leaf_sub(21, 2, &mut sa, err));
                let rsi = sa.ret as usize as *mut c_void;
                let mut ca = SiftCrtLeafArgs::default();
                ca.u[0] = core::mem::size_of::<CSiftCheck>() as u64;
                st_try!(leaf_sub(4, 1, &mut ca, err));
                let ck = &mut *ca.ret.cast_ptr::<CSiftCheck>();
                (ck.relid, ck.rows, ck.max_problems, ck.cx) = (
                    relid,
                    rsi,
                    max_problems,
                    super::pg_syms::CurrentMemoryContext,
                );
                let mut ma = SiftCrtLeafArgs::default();
                ma.i[0] = 0;
                ma.p[0] = ck.cx;
                ma.p[1] = c"sift check".as_ptr().cast_mut().cast();
                st_try!(leaf(10, &mut ma, err));
                let scratch = ma.ret as usize as *mut c_void;
                let old = sift_crt_leaf_query(1, scratch, ptr::null(), 4) as usize as *mut c_void;
                let st = crate::sys::crt::errctx_extlock::sift_rs_r3_check_relation(
                    (ck as *mut CSiftCheck).cast(),
                    relid,
                    heapall,
                    err,
                );
                let _ = sift_crt_leaf_query(1, old, ptr::null(), 4);
                MemoryContextDelete(scratch);
                st
            }
            OP_SUBXACT_WARN_FREE => SiftStatus::Ok,

            _ => super::leaf_op_par::dispatch_op_par(op, a, err),
        }
    }
}

unsafe extern "C" fn mc_same_group(
    a: *const crate::sys::shm::shm_combiner::CCombHdr,
    b: *const crate::sys::shm::shm_combiner::CCombHdr,
) -> bool {
    // SAFETY: delegates relation equality check to `sift_crt_mc_same_relation`.
    unsafe { super::runtime::sift_crt_mc_same_relation(a.cast(), b.cast()) }
}

unsafe extern "C" fn mc_apply_batch(
    ctx: *mut c_void,
    batch: *const *mut crate::sys::shm::shm_combiner::CCombHdr,
    n: u32,
) {
    // SAFETY: extracts deltas, invokes `publish(ctx, deltas, n)`, finishes batch.
    unsafe {
        #[repr(C)]
        struct CAdapter {
            publish: unsafe extern "C" fn(*mut c_void, *const *const c_void, u32) -> u64,
            ctx: *mut c_void,
        }
        let ad = &*ctx.cast::<CAdapter>();
        let mut deltas = std::vec![ptr::null::<crate::sys::crt::manifest_combiner::CManifestEntryDelta>(); n as usize];
        super::runtime::sift_crt_mc_extract_deltas(batch.cast(), n, deltas.as_mut_ptr());
        let ver = (ad.publish)(ad.ctx, deltas.as_ptr().cast(), n);
        super::runtime::sift_crt_mc_finish_batch(batch.cast(), n, ver);
    }
}

const _: () = {
    let _ = (LWLockInitialize, DefineCustomBoolVariable);
};
