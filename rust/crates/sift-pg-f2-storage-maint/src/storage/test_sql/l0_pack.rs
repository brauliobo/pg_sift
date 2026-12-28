use crate::f2::manifest::fsm::repack::sift_rs_fsm_walk_list;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{
    CSiftF2Rel, CSiftF2Store, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::l0::ops::hot::{
    sift_l0_hot_test_holders, sift_r3_l0_dir_stamp, sift_r3_l0_hot_test_draining,
    sift_r3_l0_hot_test_hold_fatal, sift_r3_l0_hot_test_promote, sift_r3_l0_slab_is_dir,
};
use crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_stamp;
use crate::f2::storage::l0::ops::stage_exports::{
    sift_r3_stage_delete_spec_abort, sift_r3_stage_flush, sift_r3_stage_get,
};
use crate::f2::storage::l0::ops::{CStageDel, st_dels};
use crate::f2::storage::test_sql::common::{
    encode_key, make_test_spec, make_tid, open_idx_share_nolock, part_l0_head_rs,
    part_tail_read_rs, partentry_is_tail_backed, read_all_partitions,
};
use crate::f2::storage::test_sql::host::{
    F2T_FROZEN_XID, LOCK_ACCESS_SHARE, LOCK_NO, LOCK_ROW_EXCL, PgUsage, RelGuard, SqlRet,
    TEST_ACCESS_EXCLUSIVE_LOCK, arg_bool, arg_i32, arg_i64, check_st, datum_record_i64s, err_msg,
    pg_usage,
};
use crate::f2::storage::test_sql::requests;
use crate::f2::storage::tier::build_anchor::{
    SiftRsTierReleaseExtentsArgs, sift_rs_tier_release_extents,
};
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::{ptr, slice};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use std::sync::Mutex;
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
use crate::f2::storage::test_sql::format_vis_zone::CF2tSourcePage;
#[repr(C)]
struct CTxnStagePrefix {
    cx: *mut sift_abi::HostMemCtx,
    _relid: u32,
    _locator: [u32; 3],
    spec: CSiftPartSpec,
}
#[repr(C)]
struct CPackExtVec {
    v: *mut sift_f2_fsm::wire::SiftFsmExtent,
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
pub fn sql_stage_routes(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let cur = pg_usage()?;
    let mut prev = match PREV_ROUTE_USAGE.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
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
fn owns_declarations(
    spec: &CSiftPartSpec,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<bool, SiftError> {
    let decls = [
        spec.preagg_decl,
        spec.map_key.cast(),
        spec.kll,
        spec.skip_decl.cast(),
    ];
    for p in decls {
        if p.is_null() {
            return Ok(false);
        }
        let mut c =
            sift_pg_base::req!(requests::MemoryContext; context: (p.cast_mut()).cast(), action: 0);
        c.call()?;
        if c.context != cx.cast() {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn sql_spec_owns_declarations(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let mut sc = sift_pg_base::req!(requests::Storage; relation: (rel.raw()).cast(), kind: 2);
    sc.call()?;
    let store = sc.store.cast::<CSiftF2Store>();
    sc.kind = 1;
    sc.call()?;
    let f2rel = sc.store.cast::<CSiftF2Rel>();
    let mut stage_ptr = ptr::null_mut();
    let mut eb = SiftErrBuf::zero();
    let st = unsafe {
        sift_r3_stage_get(
            rel.raw(),
            (&raw const (*f2rel).spec).cast(),
            &mut stage_ptr,
            &mut eb,
        )
    };
    check_st(st, &eb)?;
    let (store_spec, store_cx, stage_spec, stage_cx) = unsafe {
        let sp = &*stage_ptr.cast::<CTxnStagePrefix>();
        ((*store).spec, (*store).cx.cast::<u8>(), sp.spec, sp.cx)
    };
    let ok = owns_declarations(&store_spec, store_cx.cast())?
        && owns_declarations(&stage_spec, stage_cx)?;
    Ok(SqlRet::bool(ok))
}
pub fn sql_stage_spec_abort(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
        let spec = make_test_spec(false);
        let mut stage_ptr = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st =
            { sift_r3_stage_get(rel.raw(), (&raw const spec).cast(), &mut stage_ptr, &mut eb) };
        check_st(st, &eb)?;
        let n = arg_i32(fcinfo, 1)?;
        let tid_base = arg_i64(fcinfo, 2)?;
        let mut changed = 0i32;
        for i in 0..n {
            let (array, before) = {
                let arr = st_dels(stage_ptr);
                let b = if !arr.is_null() {
                    (*arr.offset(-1)).xmax
                } else {
                    0
                };
                (arr, b)
            };
            let key = encode_key(i64::from(i));
            { sift_r3_stage_delete_spec_abort(stage_ptr, key.as_ptr(), make_tid(tid_base, i)) }?;
            let hit = {
                !array.is_null()
                    && array == st_dels(stage_ptr)
                    && before != F2T_FROZEN_XID
                    && (*array.offset(-1)).xmax == F2T_FROZEN_XID
            };
            changed += i32::from(hit);
        }
        { sift_r3_stage_flush(rel.raw()) }?;
        let _ = size_of::<CStageDel>();
        Ok(SqlRet::i32(changed))
    }
}
pub fn sql_l0_hot_dirs(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let (_, entries) = read_all_partitions(rel.raw())?;
    let mut n = 0i32;
    for e in &entries {
        let l0_head = part_l0_head_rs(rel.raw(), e)?;
        if l0_head != INVALID_BLOCK_NUMBER {
            let mut is_dir = false;
            let mut eb = SiftErrBuf::default();
            let st = unsafe {
                sift_pg_base::guard::run_ffi(&mut eb, || {
                    sift_r3_l0_slab_is_dir(rel.raw(), e.part_id, l0_head, &mut is_dir)
                })
            };
            check_st(st, &eb)?;
            n += i32::from(is_dir);
        }
    }
    Ok(SqlRet::i32(n))
}
fn first_part_id(rel: *mut HostRel) -> Result<u64, SiftError> {
    let (_, entries) = read_all_partitions(rel)?;
    entries
        .first()
        .map(|e| e.part_id)
        .ok_or_else(|| err_msg("no partition"))
}
pub fn sql_l0_hot_hold_fatal(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let pid = first_part_id(rel.raw())?;
    unsafe { sift_r3_l0_hot_test_hold_fatal(rel.raw(), pid) }?;
    Ok(SqlRet::Void)
}
pub fn sql_l0_hot_holders(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let pid = first_part_id(rel.raw())?;
    let n = unsafe { sift_l0_hot_test_holders(rel.raw(), pid) };
    Ok(SqlRet::i32(n as i32))
}
pub fn sql_l0_hot_promote(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_ROW_EXCL)?;
    let mut first: CSiftPartitionEntry = unsafe { zeroed() };
    let mut fc = sift_pg_base::req!(requests::FindKey; relation: (rel.raw()).cast());
    fc.entry = (&raw mut first).cast();
    fc.call()?;
    let mut hot = false;
    unsafe {
        sift_r3_l0_hot_test_promote(
            rel.raw(),
            (&raw const first).cast(),
            arg_bool(fcinfo, 1)?,
            &mut hot,
        )
    }?;
    Ok(SqlRet::bool(hot))
}
pub fn sql_l0_totals(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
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
        let mut walked = CChainStamp::default();
        let mut eb = SiftErrBuf::default();
        let st = {
            sift_pg_base::guard::run_ffi(&mut eb, || {
                sift_r3_l0_slab_stamp(rel.raw(), e.part_id, tv.l0_head, &mut walked)
            })
        };
        check_st(st, &eb)?;
        let mut is_dir = false;
        let st2 = {
            sift_pg_base::guard::run_ffi(&mut eb, || {
                sift_r3_l0_slab_is_dir(rel.raw(), e.part_id, tv.l0_head, &mut is_dir)
            })
        };
        check_st(st2, &eb)?;
        let mut draining = INVALID_BLOCK_NUMBER;
        if is_dir {
            { sift_r3_l0_hot_test_draining(rel.raw(), e.part_id, tv.l0_head, &mut draining) }?;
        }
        let mut sealed = CChainStamp::default();
        if draining != INVALID_BLOCK_NUMBER {
            { sift_r3_l0_dir_stamp(rel.raw(), e.part_id, draining, (&raw mut sealed)) }?;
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
}
pub fn sql_stage_sub_scans(_fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    Ok(SqlRet::i64(unsafe { sift_stage_sub_scans as i64 }))
}
/* ---- pack ---- */
pub fn sql_pack_rehome(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, TEST_ACCESS_EXCLUSIVE_LOCK, LOCK_NO)?;
    let mut cursor = 0u64;
    let mut total = 0i64;
    loop {
        let mut c = sift_pg_base::req!(requests::RehomeOwners; relation: (rel.raw()).cast(), block: u64::from(F2T_FIRST_SLAB_BLKNO), version: cursor);
        c.call()?;
        cursor = c.version;
        if c.changed {
            break;
        }
        let moved = c.count as i32;
        if !(1..=F2T_OWNER_HEIGHT + 1).contains(&moved) {
            return Err(err_msg("rehome replaces one owner path"));
        }
        total += i64::from(moved);
    }
    Ok(SqlRet::i64(total))
}
fn drain_parts(
    rel: *mut HostRel,
    batch: *mut c_void,
    e: &CSiftPartitionEntry,
    version: u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut sr = sift_pg_base::req!(requests::BeginRead; relation: (rel).cast(), lock: true);
        sr.call()?;
        let sr_ptr = sr.reader;
        let mut keep: CSiftPartDesc = { zeroed() };
        let res = (|| -> Result<(), SiftError> {
            let mut rc = sift_pg_base::req!(requests::RecheckVersion; reader: (sr_ptr).cast());
            rc.call()?;
            if rc.version != version {
                return Err(err_msg("the fixture still has the captured list"));
            }
            let mut sc = sift_pg_base::req!(requests::OpenSource; entry: ((&raw const *e).cast_mut()).cast());
            sc.call()?;
            let cur = sc.cursor;
            let mut page: CF2tSourcePage = { zeroed() };
            loop {
                let mut nc = sift_pg_base::req!(requests::NextSource; relation: (rel).cast(), entry: ((&raw const *e).cast_mut()).cast(), cursor: (cur).cast(), page: (&raw mut page).cast());
                nc.call()?;
                if !nc.found {
                    break;
                }
                let mut gens = [0u64; F2T_SOURCE_PAGE_PARTS];
                let mut ng = 0usize;
                for i in 0..page.n as usize {
                    let d = &page.parts[i];
                    if d.dv_blk != INVALID_BLOCK_NUMBER {
                        return Err(err_msg("the packing fixture has no deletes"));
                    }
                    let mut ec = sift_pg_base::req!(requests::ExpectBatch; batch: (batch).cast(), part: ((&raw const *d).cast_mut()).cast());
                    ec.call()?;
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
                let mut ext = ptr::null_mut();
                let mut next: c_int = 0;
                {
                    sift_rs_tier_release_extents(SiftRsTierReleaseExtentsArgs {
                        rel,
                        part_id: 1,
                        parts: page.parts.as_ptr().cast(),
                        nparts: page.n as c_int,
                        gens: gens.as_ptr(),
                        ngens: ng as c_int,
                        dropped: true,
                        out_ptr: &mut ext,
                        n_out: &mut next,
                    })
                }?;
                if next > 0 {
                    let mut rc2 = sift_pg_base::req!(requests::RetireBatch; batch: (batch).cast(), extents: (ext).cast(), count: i64::from(next));
                    rc2.call()?;
                    {
                        pg_free(ext)
                    };
                }
            }
            let mut cc = sift_pg_base::req!(requests::CloseSource; cursor: (cur).cast());
            cc.call()
        })();
        let mut end_c = sift_pg_base::req!(requests::EndRead; reader: (sr_ptr).cast());
        let _ = end_c.call();
        res?;
        if keep.part_gen == 0 {
            return Err(err_msg("the replacement retains one unpacked part"));
        }
        let mut pc = sift_pg_base::req!(requests::PutBatch; batch: (batch).cast(), part: ((&raw const keep).cast_mut()).cast());
        pc.call()
    }
}
pub fn sql_pack_drain(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut e: CSiftPartitionEntry = unsafe { zeroed() };
    let mut fc =
        sift_pg_base::req!(requests::FindVersion; relation: (rel.raw()).cast(), part_id: 1);
    fc.entry = (&raw mut e).cast();
    fc.call()?;
    if !fc.found {
        return Err(err_msg("the packed test partition exists"));
    }
    let version = fc.version;
    let mut rc = sift_pg_base::req!(requests::RequireOwners; relation: (rel.raw()).cast());
    rc.call()?;
    let mut bc = sift_pg_base::req!(requests::BeginBatch; relation: (rel.raw()).cast(), entry: ((&raw const e).cast_mut()).cast(), version: version);
    bc.call()?;
    let batch = bc.batch;
    let res = (|| -> Result<bool, SiftError> {
        drain_parts(rel.raw(), batch.cast(), &e, version)?;
        let mut pc = sift_pg_base::req!(requests::PublishBatch; batch: (batch).cast());
        pc.call()?;
        Ok(pc.changed)
    })();
    let mut ec = sift_pg_base::req!(requests::EndBatch; batch: (batch).cast());
    let _ = ec.call();
    Ok(SqlRet::bool(res?))
}
pub fn sql_pack_pending(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let blk = arg_i64(fcinfo, 1)? as u32;
    let mut sc = sift_pg_base::req!(requests::ShareRoot; relation: (rel.raw()).cast());
    sc.call()?;
    let root = sc.buffer;
    let holdoff = sc.holdoff;
    let qhead = sc.head as u32;
    let mut queue = CPackExtVec {
        v: ptr::null_mut(),
        n: 0,
        cap: 0,
    };
    let mut pages = CPackExtVec {
        v: ptr::null_mut(),
        n: 0,
        cap: 0,
    };
    let nblocks = crate::f2::storage::test_sql::host::rel_info(rel.raw(), false)?.nblocks;
    let mut tail_blk = INVALID_BLOCK_NUMBER;
    let mut eb = SiftErrBuf::zero();
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_fsm_walk_list(
                rel.raw(),
                qhead,
                F2T_FSM_CLASS_QUEUE as u16,
                nblocks,
                (&raw mut queue).cast(),
                (&raw mut pages).cast(),
                &mut tail_blk,
            )
        })
    };
    let mut rel_c = sift_pg_base::req!(requests::CatchRelease; buffer: root, holdoff: holdoff);
    let _ = rel_c.call();
    check_st(st, &eb)?;
    let mut count = 0i32;
    if queue.n > 0 && !queue.v.is_null() {
        let qs = unsafe { slice::from_raw_parts(queue.v, queue.n) };
        for ex in qs {
            if blk >= ex.start && blk - ex.start < ex.nblocks {
                count += 1;
            }
        }
    }
    Ok(SqlRet::i32(count))
}
pub fn sql_pack_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let u = pg_usage()?;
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
