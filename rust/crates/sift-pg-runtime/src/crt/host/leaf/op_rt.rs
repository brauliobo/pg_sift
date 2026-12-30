use crate::abi::consts::{SIFT_PART_APPEND_SLOTS, SIFT_PART_LOCK_STRIPES};
use crate::abi::pg_types;
use crate::crt::errctx_extlock;
use crate::crt::host::leaf::queries;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    CErrorDataHead, CSiftCheck, CSiftOwnerSql, FreeErrorData, INT8ARRAYOID, MemoryContextDelete,
    SIFT_CHECK_WHOLE, SPI_OK_SELECT, sift_catalog, sift_pg_tranche_new, sift_pg_tranche_register,
};
use crate::crt::host::{ERRCODE_NULL_NOT_ALLOWED, pg_err};
use crate::crt::host::{runtime, shm};
use crate::crt::{manifest_combiner, small};
use crate::csys::shm_dsmreg::sift_rs_dsm_try;
use crate::shm::combiner;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_f2_fsm::wire;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
struct CSiftXlStructReuse {
    locator: pg_types::CRelFileLocator,
    blocks: [u32; 64],
}
sift_pg_base::pg_backend_local! {
    static PART_STRIPES_SHM: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
    static PART_APPENDS_SHM: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
}
unsafe extern "C" fn part_stripes_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let base = (((ptr as usize) + 127) & !127) as *mut u8;
        let tranche = sift_pg_tranche_new(c"sift_part_lock".as_ptr());
        for i in 0..SIFT_PART_LOCK_STRIPES {
            queries::shm_comb_qinit(base.add(i * 128).cast(), i64::from(tranche));
        }
    }
}
unsafe extern "C" fn part_appends_init(ptr: *mut c_void, _arg: *mut c_void) {
    unsafe {
        let base = (((ptr as usize) + 127) & !127) as *mut u8;
        sift_pg_base::zero::zero_slice(base, SIFT_PART_APPEND_SLOTS * 128);
    }
}
unsafe extern "C" fn mc_same_group(
    a: *const combiner::CCombHdr,
    b: *const combiner::CCombHdr,
) -> bool {
    unsafe { crate::crt::manifest_combiner::sift_rs_r3_mc_same_relation(a, b) }
}
unsafe extern "C" fn mc_apply_batch(
    ctx: *mut c_void,
    batch: *const *mut combiner::CCombHdr,
    n: u32,
) {
    unsafe {
        #[repr(C)]
        struct CAdapter {
            publish: unsafe extern "C" fn(*mut c_void, *const *const c_void, u32) -> u64,
            ctx: *mut c_void,
        }
        let ad = &*ctx.cast::<CAdapter>();
        let mut deltas =
            std::vec![ptr::null::<manifest_combiner::CManifestEntryDelta>(); n as usize];
        runtime::sift_crt_mc_extract_deltas(batch, n, deltas.as_mut_ptr());
        let ver = (ad.publish)(ad.ctx, deltas.as_ptr().cast(), n);
        runtime::sift_crt_mc_finish_batch(batch, n, ver);
    }
}
pub(crate) unsafe fn fsm_reuse_log(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
) -> Result<(), SiftError> {
    unsafe {
        let n = (a_u0 as usize).min(64);
        if n == 0 {
            return Ok(());
        }
        let mut rel_info = [0u32; 5];
        pg::sift_crt_pg_locator(a_p0.cast_const().cast(), rel_info.as_mut_ptr().cast());
        let mut rec = CSiftXlStructReuse {
            locator: pg_types::CRelFileLocator {
                spc_oid: rel_info[1],
                db_oid: rel_info[2],
                rel_number: rel_info[3],
            },
            blocks: [0; 64],
        };
        let exts = sift_pg_base::guard::opt_slice(a_p1.cast::<wire::SiftFsmExtent>(), n);
        for (dst, ext) in rec.blocks.iter_mut().zip(exts.iter()) {
            *dst = ext.start;
        }
        let wa_u0: u64 = (mem::offset_of!(CSiftXlStructReuse, blocks) + n * 4) as u64;
        pg::sift_crt_pg_record_reuse(a_p0.cast(), (&raw const rec).cast_mut().cast(), wa_u0)
    }
}
pub(crate) unsafe fn fsm_reuse_redo(a_p0: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let mut ra_p1 = core::ptr::null_mut();
        let mut ra_u0: u64 = 0;
        let ra_ret = pg::sift_crt_pg_reuse_data(a_p0.cast(), &mut ra_p1, &mut ra_u0)?;
        let len = ra_u0 as usize;
        let header = mem::offset_of!(CSiftXlStructReuse, blocks);
        if len <= header || len > mem::size_of::<CSiftXlStructReuse>() || (len - header) % 4 != 0 {
            return pg::sift_crt_pg_invalid_reuse(ra_u0);
        }
        if ra_ret == 0 {
            return Ok(());
        }
        let mut rec = <CSiftXlStructReuse as FromZeros>::new_zeroed();
        sift_pg_base::guard::copy_opt(ra_p1.cast::<u8>(), (&raw mut rec).cast::<u8>(), len);
        let count = (len - header) / 4;
        for &blk in &rec.blocks[..count] {
            pg::sift_crt_pg_replay_reuse(
                (&raw const rec.locator).cast_mut().cast(),
                u64::from(blk),
            )?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn scope_refresh_owner(a_p0: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let fc = a_p0;
        if pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 0) != 0 {
            return Err(pg_err(
                ERRCODE_NULL_NOT_ALLOWED,
                "scope follow record must not be null",
                None,
                None,
            ));
        }
        let arg0 = pg::sift_crt_pg_arg(fc.cast_const().cast(), 0);
        let mut ga_u1: u64 = 0;
        let ga_ret = pg::sift_crt_pg_first_attr(arg0, &mut ga_u1)?;
        let pairs_oid = if ga_u1 != 0 { 0u32 } else { ga_ret as u32 };
        let verified_oid = pg::sift_crt_pg_must_exist(u64::from(pairs_oid))?;
        let t0 = pg::sift_crt_pg_arg_type(fc.cast_const().cast(), 0) as u32;
        let types = [t0, INT8ARRAYOID, INT8ARRAYOID];
        let n1 = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 1) != 0;
        let n2 = pg::sift_crt_pg_arg_null(fc.cast_const().cast(), 2) != 0;
        let values = [
            arg0 as usize,
            if n1 {
                0
            } else {
                pg::sift_crt_pg_arg(fc.cast_const().cast(), 1) as usize
            },
            if n2 {
                0
            } else {
                pg::sift_crt_pg_arg(fc.cast_const().cast(), 2) as usize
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
        let prev = small::sift_rs_r3_follow_set_refreshing(true);
        let res =
            pg::sift_crt_pg_owner_sql((&raw const q).cast_mut().cast(), u64::from(verified_oid));
        let _ = small::sift_rs_r3_follow_set_refreshing(prev);
        res
    }
}
pub(crate) unsafe fn mc_submit(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_p2: *mut u8,
    a_p3: *mut u8,
    a_u0: u64,
) {
    unsafe {
        let ops = combiner::CCombOps {
            same_group: mc_same_group,
            apply: mc_apply_batch,
            max_batch: 64,
            gather_spins: 0,
            apply_unlocked: false,
        };
        shm::sift_comb_submit(
            a_p0.cast(),
            a_p1.cast(),
            &ops,
            a_p2.cast(),
            a_p3.cast(),
            a_u0 as usize,
        );
    }
}
pub(crate) fn part_stripes() -> Result<*mut u8, SiftError> {
    unsafe {
        partition_memory(
            &PART_STRIPES_SHM,
            c"sift_part_lock".as_ptr(),
            SIFT_PART_LOCK_STRIPES,
            part_stripes_init,
            true,
        )
    }
}
pub(crate) fn part_appends() -> Result<*mut u8, SiftError> {
    unsafe {
        partition_memory(
            &PART_APPENDS_SHM,
            c"sift_part_appends".as_ptr(),
            SIFT_PART_APPEND_SLOTS,
            part_appends_init,
            false,
        )
    }
}
pub(crate) unsafe fn part_lock_acq(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    a_i0: i64,
    a_i1: i64,
) -> Result<u64, SiftError> {
    unsafe { pg::sift_crt_pg_lock_partition(a_p0.cast(), a_u0, a_u1, a_i0, a_i1) }
}
pub(crate) unsafe fn check_put_prob(
    a_p0: *mut u8,
    a_p1: *mut sift_abi::PgErrorData,
    a_u0: u64,
) -> Result<(), SiftError> {
    unsafe {
        let ck = &*a_p0.cast::<CSiftCheck>();
        let ed = &*a_p1.cast::<CErrorDataHead>();
        let seg = a_u0;
        let d2 = pg::sift_crt_pg_cstring_text(ed.message.cast())?;
        let d3 = if !ed.detail.is_null() {
            pg::sift_crt_pg_cstring_text(ed.detail.cast())?
        } else {
            0
        };
        let vals: [usize; 4] = [ck.relid as usize, seg as usize, d2, d3];
        let nulls = [false, seg == SIFT_CHECK_WHOLE, false, ed.detail.is_null()];
        let res = crate::crt::host::crt_put_srf_row(ck.rows.cast(), &vals, &nulls);
        FreeErrorData(a_p1);
        res
    }
}
pub(crate) unsafe fn check_dispatch_rel(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
) -> Result<(), SiftError> {
    unsafe {
        let relid = a_u0 as u32;
        let am = queries::relid_relam(relid);
        let cat = &*sift_catalog();
        if am == cat.tbl_am {
            pg::sift_crt_pg_check_table(a_p0.cast(), a_u0)
        } else if crate::crt::host::pg_syms::sift_am_oid_is_derived(am) {
            pg::sift_crt_pg_check_derived(a_p0.cast(), a_u0)
        } else if am == cat.col_am {
            pg::sift_crt_pg_check_col(a_p0.cast(), a_u0, a_u1)
        } else {
            pg::sift_crt_pg_check_bm25(a_p0.cast(), a_u0, a_u1)
        }
    }
}
pub(crate) unsafe fn check_one_exec(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    a_i0: i64,
) -> Result<(), SiftError> {
    unsafe {
        let (fc, relid, heapall, max_problems) = (a_p0, a_u0 as u32, a_u1 != 0, a_i0 as i32);
        let rsi = pg::sift_crt_pg_init_srf(fc.cast())?;
        let ck =
            &mut *pg::sift_crt_pg_alloc_zero(ptr::null_mut(), mem::size_of::<CSiftCheck>() as u64)?
                .cast::<CSiftCheck>();
        (ck.relid, ck.rows, ck.max_problems, ck.cx) = (
            relid,
            rsi.cast(),
            max_problems,
            crate::crt::host::pg_syms::CurrentMemoryContext,
        );
        let scratch = pg::sift_crt_pg_create_allocset(ck.cx, c"sift check".as_ptr())?;
        let res = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
            sift_pg_base::pg::pg_try(|eb| {
                errctx_extlock::sift_rs_r3_check_relation(
                    core::ptr::from_mut(ck).cast(),
                    relid,
                    heapall,
                    eb,
                )
            })
        };
        MemoryContextDelete(scratch.cast());
        res
    }
}
unsafe fn partition_memory(
    cache: &'static sift_pg_base::backend_cell::PgBackendStatic<Cell<*mut u8>>,
    name: *const c_char,
    count: usize,
    init: crate::crt::host::pg_syms::SiftDsmInitFn,
    register: bool,
) -> Result<*mut u8, SiftError> {
    let mut aligned = cache.with(Cell::get);
    if aligned.is_null() {
        let mut raw = ptr::null_mut();
        sift_pg_base::pg::pg_try(|eb| unsafe {
            sift_rs_dsm_try(name, count * 128 + 128, init, true, 0, &mut raw, eb)
        })?;
        aligned = raw
            .wrapping_byte_add(raw.cast::<u8>().align_offset(128))
            .cast();
        cache.with(|c| c.set(aligned));
        if register {
            unsafe {
                sift_pg_tranche_register(c_int::from(aligned.cast::<u16>().read_unaligned()), name)
            }
        }
    }
    Ok(aligned)
}

sift_pg_base::from_zeros!(CSiftXlStructReuse);
