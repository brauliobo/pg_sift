//! SQL test harnesses for `l0_stage` and `pack`.

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;
use std::sync::Mutex;

use sift_abi::SiftErrBuf;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::fsm_repack_ffi::sift_rs_fsm_walk_list;
use crate::f2d_storage_ffi::abi::{CExtent, pg_free};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2Rel, CSiftF2Store, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_rs_tier_release_extents;
use crate::f2d_storage_ffi::test_sql::common::{
    encode_key, make_test_spec, make_tid, open_idx_share_nolock, part_l0_head_rs,
    part_tail_read_rs, partentry_is_tail_backed, read_all_partitions,
};
use crate::f2d_storage_ffi::test_sql::host::{
    F2T_FROZEN_XID, F2tCall, LOCK_ACCESS_EXCL, LOCK_ACCESS_SHARE, LOCK_NO, LOCK_ROW_EXCL, PgUsage,
    RelGuard, SqlRet, arg_bool, arg_i32, arg_i64, check_st, datum_record_i64s, err_msg, host_call,
    pg_usage,
};
use crate::r3_f2_gp_ffi::delvec_ffi::CChainStamp;
use crate::r3_f2_gp_ffi::l0_ffi::hot::{
    sift_l0_hot_test_holders, sift_r3_l0_dir_stamp, sift_r3_l0_hot_test_draining,
    sift_r3_l0_hot_test_hold_fatal, sift_r3_l0_hot_test_promote, sift_r3_l0_slab_is_dir,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_stamp;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::{
    sift_r3_stage_delete_spec_abort, sift_r3_stage_flush, sift_r3_stage_get,
};
use crate::r3_f2_gp_ffi::l0_ffi::{CStageDel, st_dels};

const F2T_FIRST_SLAB_BLKNO: u32 = 2;
const F2T_OWNER_HEIGHT: i32 = 4;
const F2T_PART_FLAG_PACKED_SLOT: u16 = 1 << 11;
use crate::f2::storage::abi::consts::F2T_SOURCE_PAGE_PARTS;
const F2T_FSM_CLASS_QUEUE: c_int = 11;

#[repr(C)]
#[derive(Copy, Clone)]
struct CRouteStats {
    entries: u64,
    descents: u64,
    pages: u64,
    misses: u64,
    checks: u64,
    moved: u64,
    stages: u64,
    deletes: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct COwnerStats {
    vals: [u64; 19],
}

#[repr(C)]
struct CF2tSourcePage {
    first: u32,
    n: u32,
    parts: [CSiftPartDesc; F2T_SOURCE_PAGE_PARTS],
}

#[repr(C)]
struct CTxnStagePrefix {
    cx: *mut c_void,
    _relid: u32,
    _locator: [u32; 3],
    spec: CSiftPartSpec,
}

#[repr(C)]
struct CExtVec {
    v: *mut CExtent,
    n: usize,
    cap: usize,
}

unsafe extern "C" {
    static mut sift_route_stats: CRouteStats;
    static sift_stage_sub_scans: u64;
    static sift_owner_stats: COwnerStats;
}

static PREV_ROUTE_USAGE: Mutex<PgUsage> = Mutex::new(PgUsage {
    shared_blks_hit: 0,
    shared_blks_read: 0,
    shared_blks_dirtied: 0,
    shared_blks_written: 0,
    temp_blks_read: 0,
    temp_blks_written: 0,
    wal_bytes: 0,
});

/* ---- l0_stage ---- */

pub fn sql_stage_routes(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let cur = pg_usage()?;
    let mut prev = match PREV_ROUTE_USAGE.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    // SAFETY: single-threaded PG backend reads and zeroes test-only `sift_route_stats`.
    let s = unsafe {
        let copy = sift_route_stats;
        sift_route_stats = zeroed();
        copy
    };
    let vals = [
        s.entries as i64,
        s.descents as i64,
        s.pages as i64,
        s.misses as i64,
        s.checks as i64,
        s.moved as i64,
        s.stages as i64,
        s.deletes as i64,
        cur.temp_blks_read - prev.temp_blks_read,
        cur.temp_blks_written - prev.temp_blks_written,
        cur.shared_blks_hit - prev.shared_blks_hit,
        cur.shared_blks_read - prev.shared_blks_read,
        cur.shared_blks_dirtied - prev.shared_blks_dirtied,
        cur.shared_blks_written - prev.shared_blks_written,
        cur.wal_bytes.wrapping_sub(prev.wal_bytes) as i64,
    ];
    *prev = cur;
    drop(prev);
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}

fn owns_declarations(spec: &CSiftPartSpec, cx: *mut c_void) -> Result<bool, SiftError> {
    let decls = [
        spec.preagg_decl,
        spec.map_key.cast::<c_void>(),
        spec.kll,
        spec.skip_decl.cast::<c_void>(),
    ];
    for p in decls {
        if p.is_null() {
            return Ok(false);
        }
        let mut c = F2tCall::default();
        c.p[0] = p.cast_mut();
        c.i[0] = 0;
        host_call(15, &mut c)?;
        if c.p[0] != cx {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn sql_spec_owns_declarations(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let mut sc = F2tCall::default();
    sc.p[0] = rel.raw();
    sc.i[0] = 2;
    host_call(110, &mut sc)?;
    let store = sc.p[1].cast::<CSiftF2Store>();

    sc.i[0] = 1;
    host_call(110, &mut sc)?;
    let f2rel = sc.p[1].cast::<CSiftF2Rel>();

    let mut stage_ptr = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `f2rel` is valid; `sift_r3_stage_get` returns `SiftStatus`.
    let st = unsafe {
        sift_r3_stage_get(
            rel.raw(),
            (&raw const (*f2rel).spec).cast(),
            &mut stage_ptr,
            &mut eb,
        )
    };
    check_st(st, &eb)?;
    // SAFETY: `store` and `stage_ptr` are valid opened handles.
    let (store_spec, store_cx, stage_spec, stage_cx) = unsafe {
        let sp = &*stage_ptr.cast::<CTxnStagePrefix>();
        ((*store).spec, (*store).cx.cast::<c_void>(), sp.spec, sp.cx)
    };
    let ok = owns_declarations(&store_spec, store_cx)? && owns_declarations(&stage_spec, stage_cx)?;
    Ok(SqlRet::bool(ok))
}

pub fn sql_stage_spec_abort(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let spec = make_test_spec(false);
    let mut stage_ptr = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_stage_get` returns `SiftStatus`.
    let st =
        unsafe { sift_r3_stage_get(rel.raw(), (&raw const spec).cast(), &mut stage_ptr, &mut eb) };
    check_st(st, &eb)?;
    let n = arg_i32(fcinfo, 1)?;
    let tid_base = arg_i64(fcinfo, 2)?;
    let mut changed = 0i32;

    for i in 0..n {
        // SAFETY: `stage_ptr` is a valid `SiftTxnStage`; reading `array[-1].xmax` matches the C regression test for negative-index overwrite.
        let (array, before) = unsafe {
            let arr = st_dels(stage_ptr);
            let b = if !arr.is_null() {
                (*arr.offset(-1)).xmax
            } else {
                0
            };
            (arr, b)
        };
        let key = encode_key(i64::from(i));
        let mut deb = SiftErrBuf::zeroed();
        // SAFETY: `sift_r3_stage_delete_spec_abort` returns `SiftStatus`.
        let dst = unsafe {
            sift_r3_stage_delete_spec_abort(
                stage_ptr.cast(),
                key.as_ptr(),
                make_tid(tid_base, i),
                &mut deb,
            )
        };
        check_st(dst, &deb)?;
        // SAFETY: check whether `array[-1].xmax` transitioned to `FrozenTransactionId`.
        let hit = unsafe {
            !array.is_null()
                && array == st_dels(stage_ptr)
                && before != F2T_FROZEN_XID
                && (*array.offset(-1)).xmax == F2T_FROZEN_XID
        };
        changed += i32::from(hit);
    }
    let mut feb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_stage_flush` returns `SiftStatus`.
    let fst = unsafe { sift_r3_stage_flush(rel.raw(), &mut feb) };
    check_st(fst, &feb)?;
    let _ = size_of::<CStageDel>();
    Ok(SqlRet::i32(changed))
}

pub fn sql_l0_hot_dirs(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let (_, entries) = read_all_partitions(rel.raw())?;
    let mut n = 0i32;
    for e in &entries {
        let l0_head = part_l0_head_rs(rel.raw(), e)?;
        if l0_head != INVALID_BLOCK_NUMBER {
            let mut is_dir = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `sift_r3_l0_slab_is_dir` returns `SiftStatus`.
            let st = unsafe {
                sift_r3_l0_slab_is_dir(rel.raw(), e.part_id, l0_head, &mut is_dir, &mut eb)
            };
            check_st(st, &eb)?;
            n += i32::from(is_dir);
        }
    }
    Ok(SqlRet::i32(n))
}

fn first_part_id(rel: *mut c_void) -> Result<u64, SiftError> {
    let (_, entries) = read_all_partitions(rel)?;
    entries
        .first()
        .map(|e| e.part_id)
        .ok_or_else(|| err_msg("no partition"))
}

pub fn sql_l0_hot_hold_fatal(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let pid = first_part_id(rel.raw())?;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_l0_hot_test_hold_fatal` returns `SiftStatus`.
    let st = unsafe { sift_r3_l0_hot_test_hold_fatal(rel.raw(), pid, &mut eb) };
    check_st(st, &eb)?;
    Ok(SqlRet::Void)
}

pub fn sql_l0_hot_holders(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let pid = first_part_id(rel.raw())?;
    // SAFETY: `sift_l0_hot_test_holders` is non-throwing Rust.
    let n = unsafe { sift_l0_hot_test_holders(rel.raw(), pid) };
    Ok(SqlRet::i32(n as i32))
}

pub fn sql_l0_hot_promote(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_ROW_EXCL)?;
    // SAFETY: `CSiftPartitionEntry` is POD.
    let mut first: CSiftPartitionEntry = unsafe { zeroed() };
    let mut fc = F2tCall::default();
    fc.p[0] = rel.raw();
    fc.p[2] = (&raw mut first).cast();
    host_call(50, &mut fc)?;
    let mut hot = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_l0_hot_test_promote` returns `SiftStatus`.
    let st = unsafe {
        sift_r3_l0_hot_test_promote(
            rel.raw(),
            (&raw const first).cast(),
            arg_bool(fcinfo, 1)?,
            &mut hot,
            &mut eb,
        )
    };
    check_st(st, &eb)?;
    Ok(SqlRet::bool(hot))
}

pub fn sql_l0_totals(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let (_, entries) = read_all_partitions(rel.raw())?;
    let Some(e) = entries.first().copied() else {
        return Ok(SqlRet::Null);
    };
    if !partentry_is_tail_backed(&e) {
        return Ok(SqlRet::Null);
    }
    let tv = part_tail_read_rs(rel.raw(), &e, None)?;
    if tv.l0_head == INVALID_BLOCK_NUMBER {
        return Ok(SqlRet::Null);
    }
    // SAFETY: `CChainStamp` is POD.
    let mut walked: CChainStamp = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_l0_slab_stamp` returns `SiftStatus`.
    let st =
        unsafe { sift_r3_l0_slab_stamp(rel.raw(), e.part_id, tv.l0_head, &mut walked, &mut eb) };
    check_st(st, &eb)?;

    let mut is_dir = false;
    let st2 = unsafe {
        // SAFETY: `sift_r3_l0_slab_is_dir` returns `SiftStatus`.
        sift_r3_l0_slab_is_dir(rel.raw(), e.part_id, tv.l0_head, &mut is_dir, &mut eb)
    };
    check_st(st2, &eb)?;
    let mut draining = INVALID_BLOCK_NUMBER;
    if is_dir {
        // SAFETY: `sift_r3_l0_hot_test_draining` returns `SiftStatus`.
        let st3 = unsafe {
            sift_r3_l0_hot_test_draining(rel.raw(), e.part_id, tv.l0_head, &mut draining, &mut eb)
        };
        check_st(st3, &eb)?;
    }
    // SAFETY: `CChainStamp` is POD.
    let mut sealed: CChainStamp = unsafe { zeroed() };
    if draining != INVALID_BLOCK_NUMBER {
        // SAFETY: `sift_r3_l0_dir_stamp` returns `SiftStatus`.
        let st4 = unsafe {
            sift_r3_l0_dir_stamp(
                rel.raw(),
                e.part_id,
                draining,
                (&raw mut sealed).cast(),
                &mut eb,
            )
        };
        check_st(st4, &eb)?;
    }
    drop(rel);
    let vals = [
        i64::from(tv.l0_head),
        i64::from(tv.l0_pages),
        tv.l0_rows as i64,
        i64::from(walked.pages),
        walked.count as i64,
        i64::from(sealed.pages),
        sealed.count as i64,
    ];
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}

pub fn sql_stage_sub_scans(_fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    // SAFETY: backend-local counter read.
    Ok(SqlRet::i64(unsafe { sift_stage_sub_scans as i64 }))
}

/* ---- pack ---- */

pub fn sql_pack_rehome(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_EXCL, LOCK_NO)?;
    let mut cursor = 0u64;
    let mut total = 0i64;
    loop {
        let mut c = F2tCall::default();
        c.p[0] = rel.raw();
        c.u[0] = u64::from(F2T_FIRST_SLAB_BLKNO);
        c.u[1] = cursor;
        host_call(52, &mut c)?;
        cursor = c.u[1];
        if c.b[0] {
            break;
        }
        let moved = c.i[0] as i32;
        if !(1..=F2T_OWNER_HEIGHT + 1).contains(&moved) {
            return Err(err_msg("rehome replaces one owner path"));
        }
        total += i64::from(moved);
    }
    Ok(SqlRet::i64(total))
}

fn drain_parts(
    rel: *mut c_void,
    batch: *mut c_void,
    e: &CSiftPartitionEntry,
    version: u64,
) -> Result<(), SiftError> {
    let mut sr = F2tCall::default();
    sr.p[0] = rel;
    sr.b[0] = true;
    host_call(61, &mut sr)?;
    let sr_ptr = sr.p[1];

    let mut keep: CSiftPartDesc = unsafe {
        // SAFETY: `CSiftPartDesc` is POD.
        zeroed()
    };
    let res = (|| -> Result<(), SiftError> {
        let mut rc = F2tCall::default();
        rc.p[0] = sr_ptr;
        host_call(63, &mut rc)?;
        if rc.u[0] != version {
            return Err(err_msg("the fixture still has the captured list"));
        }
        let mut sc = F2tCall::default();
        sc.p[0] = (&raw const *e).cast_mut().cast();
        host_call(64, &mut sc)?;
        let cur = sc.p[1];
        // SAFETY: `CF2tSourcePage` is POD.
        let mut page: CF2tSourcePage = unsafe { zeroed() };
        loop {
            let mut nc = F2tCall::default();
            nc.p[0] = rel;
            nc.p[1] = (&raw const *e).cast_mut().cast();
            nc.p[2] = cur;
            nc.p[3] = (&raw mut page).cast();
            host_call(65, &mut nc)?;
            if !nc.b[0] {
                break;
            }
            let mut gens = [0u64; F2T_SOURCE_PAGE_PARTS];
            let mut ng = 0usize;
            for i in 0..page.n as usize {
                let d = &page.parts[i];
                if d.dv_blk != INVALID_BLOCK_NUMBER {
                    return Err(err_msg("the packing fixture has no deletes"));
                }
                let mut ec = F2tCall::default();
                ec.p[0] = batch;
                ec.p[1] = (&raw const *d).cast_mut().cast();
                host_call(56, &mut ec)?;
                if (d.flags & F2T_PART_FLAG_PACKED_SLOT) != 0 {
                    continue;
                }
                if keep.part_gen == 0 {
                    keep = *d;
                } else {
                    gens[ng] = d.part_gen;
                    ng += 1;
                }
            }
            let mut ext: *mut CExtent = ptr::null_mut();
            let mut next: c_int = 0;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `sift_rs_tier_release_extents` returns `SiftStatus`.
            let st = unsafe {
                sift_rs_tier_release_extents(
                    rel,
                    1,
                    page.parts.as_ptr().cast::<c_void>(),
                    page.n as c_int,
                    gens.as_ptr(),
                    ng as c_int,
                    true,
                    &mut ext,
                    &mut next,
                    &mut eb,
                )
            };
            check_st(st, &eb)?;
            if next > 0 {
                let mut rc2 = F2tCall::default();
                rc2.p[0] = batch;
                rc2.p[1] = ext.cast();
                rc2.i[0] = i64::from(next);
                host_call(57, &mut rc2)?;
                // SAFETY: `ext` was palloc'd by `sift_rs_tier_release_extents`.
                unsafe { pg_free(ext.cast()) };
            }
        }
        let mut cc = F2tCall::default();
        cc.p[0] = cur;
        host_call(66, &mut cc)
    })();

    let mut end_c = F2tCall::default();
    end_c.p[0] = sr_ptr;
    let _ = host_call(62, &mut end_c);
    res?;
    if keep.part_gen == 0 {
        return Err(err_msg("the replacement retains one unpacked part"));
    }
    let mut pc = F2tCall::default();
    pc.p[0] = batch;
    pc.p[1] = (&raw const keep).cast_mut().cast();
    host_call(58, &mut pc)
}

pub fn sql_pack_drain(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    // SAFETY: `CSiftPartitionEntry` is POD.
    let mut e: CSiftPartitionEntry = unsafe { zeroed() };
    let mut fc = F2tCall::default();
    fc.p[0] = rel.raw();
    fc.u[0] = 1;
    fc.p[2] = (&raw mut e).cast();
    host_call(51, &mut fc)?;
    if !fc.b[0] {
        return Err(err_msg("the packed test partition exists"));
    }
    let version = fc.u[1];
    let mut rc = F2tCall::default();
    rc.p[0] = rel.raw();
    host_call(53, &mut rc)?;

    let mut bc = F2tCall::default();
    bc.p[0] = rel.raw();
    bc.p[1] = (&raw const e).cast_mut().cast();
    bc.u[0] = version;
    host_call(55, &mut bc)?;
    let batch = bc.p[2];

    let res = (|| -> Result<bool, SiftError> {
        drain_parts(rel.raw(), batch, &e, version)?;
        let mut pc = F2tCall::default();
        pc.p[0] = batch;
        host_call(59, &mut pc)?;
        Ok(pc.b[0])
    })();
    let mut ec = F2tCall::default();
    ec.p[0] = batch;
    let _ = host_call(60, &mut ec);
    Ok(SqlRet::bool(res?))
}

pub fn sql_pack_pending(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let blk = arg_i64(fcinfo, 1)? as u32;
    let mut sc = F2tCall::default();
    sc.p[0] = rel.raw();
    host_call(82, &mut sc)?;
    let root = sc.i[0];
    let holdoff = sc.u[0];
    let qhead = sc.u[1] as u32;

    let mut queue = CExtVec {
        v: ptr::null_mut(),
        n: 0,
        cap: 0,
    };
    let mut pages = CExtVec {
        v: ptr::null_mut(),
        n: 0,
        cap: 0,
    };
    let nblocks = crate::f2d_storage_ffi::test_sql::host::rel_info(rel.raw(), false)?.nblocks;
    let mut tail_blk = INVALID_BLOCK_NUMBER;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_fsm_walk_list` returns `SiftStatus`.
    let st = unsafe {
        sift_rs_fsm_walk_list(
            rel.raw(),
            qhead,
            F2T_FSM_CLASS_QUEUE as u16,
            nblocks,
            (&raw mut queue).cast(),
            (&raw mut pages).cast(),
            &mut tail_blk,
            &mut eb,
        )
    };
    let mut rel_c = F2tCall::default();
    rel_c.i[0] = root;
    rel_c.u[0] = holdoff;
    let _ = host_call(87, &mut rel_c);
    check_st(st, &eb)?;

    let mut count = 0i32;
    if queue.n > 0 && !queue.v.is_null() {
        // SAFETY: `queue.v` has `queue.n` valid `CExtent` entries.
        let qs = unsafe { slice::from_raw_parts(queue.v, queue.n) };
        for ex in qs {
            if blk >= ex.start && blk - ex.start < ex.nblocks {
                count += 1;
            }
        }
    }
    Ok(SqlRet::i32(count))
}

pub fn sql_pack_stats(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let u = pg_usage()?;
    // SAFETY: backend-local `sift_owner_stats`.
    let ow = unsafe { sift_owner_stats.vals };
    let mut vals = [0i64; 26];
    for i in 0..19 {
        vals[i] = ow[i] as i64;
    }
    vals[19] = u.shared_blks_hit;
    vals[20] = u.shared_blks_read;
    vals[21] = u.shared_blks_dirtied;
    vals[22] = u.shared_blks_written;
    vals[23] = u.wal_bytes as i64;
    vals[24] = u.temp_blks_read;
    vals[25] = u.temp_blks_written;
    Ok(SqlRet::Datum(datum_record_i64s(fcinfo, &vals)?))
}
