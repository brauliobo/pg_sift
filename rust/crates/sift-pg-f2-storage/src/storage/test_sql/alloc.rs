//! SQL test harnesses for `alloc` (FSM allocator, reclaim, sweep, tail shrink/relocate,
//! dump, encodings, leaf zones, L0 stage/slab, deletes, deletion vectors, visibility,
//! packing, pin scale/codec, and lease eviction).

use core::ffi::c_int;
use core::mem::{size_of, zeroed};
use core::{ptr, slice};

use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::caps::SIFT_ROCOMPAT_META_INLINE;
use sift_host::SiftError;

use crate::f2::manifest::fsm_release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_alloc_meta,
    sift_rs_uncommitted_guard_track_extents, sift_uncommitted_guard_abort_quiet,
    sift_uncommitted_guard_disarm, sift_uncommitted_guard_init,
};
use crate::f2::manifest::fsm_shrink::{CSiftTailShrinkResult, sift_rs_fsm_tail_shrink};
use crate::f2::manifest::slab_reclaim_api::CAtomicFsmRecycleCounters;
use crate::f2::storage::abi::base::{CColPred, CColValue, CExtent, SEC_ZONES, pg_free};
use crate::f2::storage::abi::granule::{CStrCell, CZone, SIFT_ENC_MASK};
use crate::f2::storage::abi::structs::{CSiftF2Rel, CSiftPartSpec};
use crate::f2::storage::granule::core::{
    sift_rs_granule_ints, sift_rs_granule_strs_range, sift_rs_granule_tids_head,
};
use crate::f2::storage::l0::zone_verdict::{ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::test_sql::common::{
    col_meta_read, enc_label, find_gen_rs, find_parts_rs, fsm_check_rs, gen_row,
    granule_chunk_refs, make_test_spec, make_tid, manifest_check, open_idx_share_nolock,
    open_part_granule_rs, part_granule_dir_rs, part_open_rs, part_read_sec_bytes_rs,
    part_read_tids_rs, part_section_rs,
};
use crate::f2::storage::test_sql::format_vis_zone::CF2tColSchema;
use crate::f2::storage::test_sql::host::{
    F2T_FORMAT2_MAJOR, F2tCall, LOCK_NO, LOCK_ROW_EXCL, RelGuard, SqlRet, arg_bool, arg_bytes,
    arg_i32, arg_i64, arg_opt_bool, arg_string, check_st, d_bool, d_i32, d_i64, datum_record,
    err_msg, host_call, pg_xact_ctx, rel_info, srf_begin, srf_put,
};

const F2T_FSM_NCLASSES: usize = 11;

const F2T_COLOP_EQ: i32 = 1;
const F2T_COLOP_IN: i32 = 7;

unsafe extern "C" {
    static sift_fsm_recycle_counters: CAtomicFsmRecycleCounters;
}

pub(super) fn slab_spec(rel: *mut HostRel) -> Result<CSiftPartSpec, SiftError> {
    let info = rel_info(rel, false)?;
    if info.is_col_index && info.col_format_major == F2T_FORMAT2_MAJOR {
        let mut c = F2tCall::default().p(0, rel).with_i([1]);
        host_call(110, &mut c)?;
        // SAFETY: `sift_f2_rel` returns a valid `CSiftF2Rel`.
        return Ok(unsafe { (*c.p[1].cast::<CSiftF2Rel>()).spec });
    }
    Ok(make_test_spec(false))
}

pub fn sql_f2_alloc(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut e = CExtent::default();
    let mut c = F2tCall::default().p(0, rel.raw());
    c.i[0] = i64::from(arg_i32(fcinfo, 1)?);
    c.p[1] = (&raw mut e).cast();
    host_call(70, &mut c)?;
    let v = [d_i64(i64::from(e.start)), d_i32(e.nblocks as i32)];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 2])?))
}

pub fn sql_f2_alloc_below(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let rsi = srf_begin(fcinfo)?;
    let mut ext = [CExtent::default(); F2T_FSM_NCLASSES + 1];
    let mut c = F2tCall::default().p(0, rel.raw());
    c.u[0] = arg_i64(fcinfo, 1)? as u64;
    c.u[1] = arg_i64(fcinfo, 2)? as u64;
    c.b[0] = false;
    c.p[1] = ext.as_mut_ptr().cast();
    c.i[0] = (F2T_FSM_NCLASSES + 1) as i64;
    host_call(71, &mut c)?;
    for ex in &ext[..c.i[1] as usize] {
        let v = [d_i64(i64::from(ex.start)), d_i32(ex.nblocks as i32)];
        srf_put(rsi, &v, &[false; 2])?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_alloc_stream(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let rsi = srf_begin(fcinfo)?;
    let nblocks = arg_i64(fcinfo, 1)? as u64;
    let mut ext = vec![CExtent::default(); nblocks as usize + 1];
    let mut c = F2tCall::default().p(0, rel.raw());
    c.u[0] = nblocks;
    c.p[1] = ext.as_mut_ptr().cast();
    c.i[0] = ext.len() as i64;
    host_call(72, &mut c)?;
    for ex in &ext[..c.i[1] as usize] {
        let v = [d_i64(i64::from(ex.start)), d_i32(ex.nblocks as i32)];
        srf_put(rsi, &v, &[false; 2])?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_meta_alloc(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut c = F2tCall::default().p(0, rel.raw());
    host_call(73, &mut c)?;
    Ok(SqlRet::i64(c.u[0] as i64))
}

pub fn sql_f2_release(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let start = arg_i64(fcinfo, 1)? as u32;
    let cnt = arg_i32(fcinfo, 2)? as u32;
    let safe = arg_string(fcinfo, 3)?;
    let split = safe == "future_blocks";
    let n = if split { cnt as usize } else { 1 };
    let x = if safe == "now" {
        pg_xact_ctx(2)?.top_fxid
    } else if split || safe == "future" {
        pg_xact_ctx(4)?.next_fxid.wrapping_add(1_000_000)
    } else {
        0
    };
    let ext: Vec<CExtent> = (0..n)
        .map(|i| CExtent {
            start: start + i as u32,
            nblocks: if split { 1 } else { cnt },
        })
        .collect();
    let mut c = F2tCall::default()
        .ptrs((rel.raw(), ext.as_ptr().cast_mut()))
        .with_i([n as i64])
        .with_u([x]);
    host_call(74, &mut c)?;
    Ok(SqlRet::Void)
}

pub fn sql_f2_release_retry(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let ext = [
        CExtent {
            start: arg_i64(fcinfo, 1)? as u32,
            nblocks: 31,
        },
        CExtent {
            start: arg_i64(fcinfo, 2)? as u32,
            nblocks: 1,
        },
    ];
    // SAFETY: `CSiftUncommittedGuard` is POD.
    let mut guard: Box<CSiftUncommittedGuard> = Box::new(unsafe { zeroed() });
    // SAFETY: `sift_uncommitted_guard_init` initializes `guard`.
    unsafe { sift_uncommitted_guard_init(&mut *guard, rel.raw()) };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_uncommitted_guard_track_extents` returns `SiftStatus`; `CExtent` matches `CSiftExtent`.
    let track_st = unsafe {
        sift_rs_uncommitted_guard_track_extents(
            &mut *guard,
            ext.as_ptr().cast(),
            ext.len() as c_int,
            &mut eb,
        )
    };
    if track_st != sift_abi::SiftStatus::Ok {
        // SAFETY: disarm before returning error.
        unsafe { sift_uncommitted_guard_disarm(&mut *guard) };
        check_st(track_st, &eb)?;
    }

    let mut rc = F2tCall::default()
        .ptrs((rel.raw(), (&raw mut *guard)))
        .with_i([2]);
    let first = host_call(80, &mut rc);
    let res = if first.is_err() {
        // SAFETY: `guard.ext` has `guard.next` entries remaining.
        let ok = guard.next == 1 && !guard.ext.is_null() && unsafe { (*guard.ext).nblocks < 31 };
        if !ok {
            Err(err_msg(
                "the interrupted release must have one partial extent left",
            ))
        } else {
            let mut pc = F2tCall::default().with_i([3]);
            host_call(80, &mut pc)?;
            host_call(80, &mut rc)
        }
    } else {
        Ok(())
    };
    // SAFETY: always disarm guard on exit.
    unsafe { sift_uncommitted_guard_disarm(&mut *guard) };
    res?;
    Ok(SqlRet::Void)
}

pub fn sql_f2_release_uncommitted(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    // SAFETY: `CSiftUncommittedGuard` is POD.
    let mut guard: Box<CSiftUncommittedGuard> = Box::new(unsafe { zeroed() });
    // SAFETY: `sift_uncommitted_guard_init` initializes `guard`.
    unsafe { sift_uncommitted_guard_init(&mut *guard, rel.raw()) };
    let mut eb = SiftErrBuf::zeroed();
    let mut blk = INVALID_BLOCK_NUMBER;
    let st = (0..arg_i32(fcinfo, 1)?).fold(sift_abi::SiftStatus::Ok, |st, _| match st {
        // SAFETY: `guard` is armed and `blk` is writable.
        sift_abi::SiftStatus::Ok => unsafe {
            sift_rs_uncommitted_guard_alloc_meta(&mut *guard, rel.raw(), &mut blk, &mut eb)
        },
        failed => failed,
    });
    // SAFETY: releases every tracked page and frees the guard's array.
    unsafe { sift_uncommitted_guard_abort_quiet(&mut *guard) };
    check_st(st, &eb)?;
    Ok(SqlRet::Void)
}

pub fn sql_f2_epoch_unwind(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let enter = arg_bool(fcinfo, 1)?;
    let mut c = F2tCall::default().p(0, rel.raw()).with_b([enter]);
    host_call(86, &mut c)?;
    let ok = if enter {
        c.u[0] != 0
    } else {
        c.u[0] == u64::MAX
    };
    Ok(SqlRet::bool(ok))
}

pub fn sql_f2_reclaim(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut c = F2tCall::default().p(0, rel.raw());
    host_call(75, &mut c)?;
    Ok(SqlRet::i64(c.u[0] as i64))
}

pub fn sql_f2_reclaim_batch(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut c = F2tCall::default().p(0, rel.raw());
    host_call(81, &mut c)?;
    Ok(SqlRet::Void)
}

pub fn sql_f2_sweep(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut c = F2tCall::default().p(0, rel.raw());
    host_call(76, &mut c)?;
    Ok(SqlRet::i64(c.u[0] as i64))
}

pub fn sql_f2_extend_file(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let blocks = arg_i64(fcinfo, 1)?;
    let mut c = F2tCall::default()
        .p(0, rel.raw())
        .with_i([5])
        .with_u([blocks as u64]);
    host_call(23, &mut c)?;
    Ok(SqlRet::i64(blocks))
}

pub fn sql_f2_bulk_extent(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut e = CExtent::default();
    let mut c = F2tCall::default().p(0, rel.raw());
    c.u[0] = arg_i32(fcinfo, 1)? as u32 as u64;
    c.p[1] = (&raw mut e).cast();
    host_call(77, &mut c)?;
    let mut rc = F2tCall::default()
        .ptrs((rel.raw(), (&raw const e).cast_mut()))
        .with_i([1]);
    host_call(74, &mut rc)?;
    Ok(SqlRet::i64(i64::from(e.start)))
}

pub fn sql_f2_tail_shrink(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    // SAFETY: `CSiftTailShrinkResult` is POD.
    let mut r: CSiftTailShrinkResult = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_fsm_tail_shrink` returns `SiftStatus`.
    let st = unsafe { sift_rs_fsm_tail_shrink(rel.raw(), false, &mut r, &mut eb) };
    check_st(st, &eb)?;
    let m = col_meta_read(rel.raw())?;
    let nblocks = rel_info(rel.raw(), false)?.nblocks;
    let v = [
        d_i64(r.pages_freed as i64),
        d_bool(r.lock_skipped),
        d_i64(i64::from(m.high_water)),
        d_i64(i64::from(nblocks)),
    ];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 4])?))
}

pub fn sql_f2_tail_relocate(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_col_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let step = arg_opt_bool(fcinfo, 1)?.unwrap_or(false);
    let mut bc = F2tCall::default().p(0, rel.raw()).with_i([0]);
    bc.b[1] = step;
    host_call(88, &mut bc)?;
    let trace = bc.b[0];

    let mut rc = F2tCall::default().p(0, rel.raw()).with_i([1]);
    let run_res = host_call(88, &mut rc);

    let mut ec = F2tCall::default().with_i([2]).with_b([trace, step]);
    let _ = host_call(88, &mut ec);
    run_res?;
    Ok(SqlRet::i64(i64::from(rel_info(rel.raw(), false)?.nblocks)))
}

pub fn sql_f2_part_blocks(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let (_, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    for p in &parts {
        let v = [
            d_i64(p.part_gen as i64),
            d_i64(i64::from(p.header_blk)),
            d_i64(i64::from(p.dv_blk)),
        ];
        srf_put(rsi, &v, &[false, false, p.dv_blk == INVALID_BLOCK_NUMBER])?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_meta_inline(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    // SAFETY: `SiftColMetaPageData` is POD.
    let mut m: SiftColMetaPageData = unsafe { zeroed() };
    let mut c = F2tCall::default()
        .ptrs((rel.raw(), &raw mut m))
        .with_b([true]);
    host_call(40, &mut c)?;
    let n = c.u[0] as i32;
    let _ = manifest_check(rel.raw())?;
    let v = [
        d_i32(i32::from(m.inline_off)),
        d_i32(i32::from(m.inline_len)),
        d_i32(n),
        d_bool((m.common.ro_compat_flags & SIFT_ROCOMPAT_META_INLINE) != 0),
    ];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 4])?))
}

pub fn sql_f2_fsm(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let st = fsm_check_rs(rel.raw())?;
    let mut s = String::new();
    for c in 0..F2T_FSM_NCLASSES {
        s.push_str(&format!("c{c}={} ", st.class_extents[c]));
    }
    s.push_str(&format!(
        "queue={}/{} meta_free={}/{}",
        st.quarantine_extents, st.quarantine_blocks, st.meta_free, st.meta_total
    ));
    SqlRet::text(&s)
}

pub fn sql_f2_fsm_recycle_stats(_fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    use core::sync::atomic::Ordering;
    // SAFETY: `sift_fsm_recycle_counters` is an exported struct of `AtomicU64` counters.
    let (sl, sf, pg, rh, sc) = unsafe {
        let c = &sift_fsm_recycle_counters;
        (
            c.slabs_recycled.load(Ordering::Relaxed),
            c.suffix_blocks_recycled.load(Ordering::Relaxed),
            c.pages_recycled.load(Ordering::Relaxed),
            c.sparse_pages_rehomed.load(Ordering::Relaxed),
            c.dir_scans.load(Ordering::Relaxed),
        )
    };
    SqlRet::text(&format!(
        "slabs={sl} suffix={sf} pages={pg} rehomed={rh} scans={sc}"
    ))
}

pub fn sql_f2_encs(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let mut counts = [[0i32; 32]; 64];
    let mut nchunks = 0usize;
    for pd in &parts {
        let part = part_open_rs(rel.raw(), pd.header_blk, pd.part_gen, entry.part_id as u32)?;
        // SAFETY: `part` is a valid opened `CSiftPart`.
        let ng = unsafe { (*part).hdr.ngranules };
        for g in 0..ng {
            let (rec, _gd, v) = open_part_granule_rs(rel.raw(), part, g)?;
            let crefs = granule_chunk_refs(&v, 64);
            nchunks = nchunks.max(crefs.len());
            for (c, cr) in crefs.iter().enumerate() {
                counts[c][(cr.enc & SIFT_ENC_MASK & 31) as usize] += 1;
            }
            // SAFETY: free granule record buffer.
            unsafe { pg_free(rec.cast()) };
        }
    }
    let mut out = String::new();
    for c in 0..nchunks {
        for e in 0..32 {
            if counts[c][e] > 0 {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&format!(
                    "{}:{}*{}",
                    c as i32 - 1,
                    enc_label(e as u16),
                    counts[c][e]
                ));
            }
        }
    }
    SqlRet::text(&out)
}

pub fn sql_f2_leaf_zones(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let leaf = arg_i32(fcinfo, 3)?;
    let op = if arg_i32(fcinfo, 4)? == 0 {
        F2T_COLOP_EQ
    } else {
        F2T_COLOP_IN
    };
    let lit = arg_bytes(fcinfo, 5)?;
    let mut rc = F2tCall::default().p(0, rel.raw()).with_i([0]);
    host_call(110, &mut rc)?;
    // SAFETY: `op 110` returns valid `CF2tColSchema`.
    let col_def = unsafe { &*(*rc.p[2].cast::<CF2tColSchema>()).cols.add(leaf as usize) };
    // SAFETY: `CColValue` and `CColPred` are POD.
    let mut val: CColValue = unsafe { zeroed() };
    val.v_bits = lit.as_ptr() as usize as u64;
    val.len = lit.len() as u32;
    let mut pred: CColPred = unsafe { zeroed() };
    pred.col = leaf;
    pred.op = op;
    pred.nvals = 1;
    pred.vals = &raw const val;

    let mut none = 0i32;
    let mut maybe = 0i32;
    let mut total = 0i32;
    let mut flags = 0u32;
    for pd in &parts {
        let part = part_open_rs(rel.raw(), pd.header_blk, pd.part_gen, entry.part_id as u32)?;
        let Some(zs) = part_section_rs(part, SEC_ZONES) else {
            continue;
        };
        // SAFETY: `part` is valid.
        let ng = unsafe { (*part).hdr.ngranules };
        for g in 0..ng {
            let mut zb = [0u8; size_of::<CZone>()];
            let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * (size_of::<CZone>() as u64);
            part_read_sec_bytes_rs(rel.raw(), part, &zs, off, &mut zb)?;
            // SAFETY: `CZone` is POD.
            let z = unsafe { ptr::read_unaligned(zb.as_ptr().cast::<CZone>()) };
            flags |= z.flags;
            // SAFETY: `sift_f2_zone_verdict` is pure Rust.
            let v = unsafe {
                sift_f2_zone_verdict(
                    (&raw const *col_def).cast(),
                    (&raw const pred).cast(),
                    (&raw const z).cast(),
                    SIFT_GRANULE_ROWS as u32,
                    false,
                    ptr::null_mut(),
                )
            };
            if matches!(v, ZoneVerdict::ZNone) {
                none += 1;
            } else {
                maybe += 1;
            }
            total += 1;
        }
    }
    SqlRet::text(&format!("{none}/{maybe}/{total}/{flags:x}"))
}

pub fn sql_f2_dump(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let base = arg_i64(fcinfo, 4)?;
    let tid_base = arg_i64(fcinfo, 5)?;
    let mode = arg_i32(fcinfo, 6)?;
    let p = part_open_rs(rel.raw(), d.header_blk, d.part_gen, entry.part_id as u32)?;
    let dir = part_granule_dir_rs(rel.raw(), p)?;
    // SAFETY: `p` is valid.
    let ng = unsafe { (*p).hdr.ngranules };
    let mut bad = 0u64;
    let mut rows = 0u64;
    let mut encs = String::new();
    let mut eb = SiftErrBuf::zeroed();

    for g in 0..ng {
        let (_rec, gd, v) = open_part_granule_rs(rel.raw(), p, g)?;
        let nr = gd.nrows as usize;
        let tids_ptr = part_read_tids_rs(rel.raw(), p, dir, g)?;
        let mut tids2 = vec![0u64; nr];
        let mut k = vec![0i64; nr];
        let mut m = vec![0i64; nr];
        let mut dm = vec![0i64; nr];
        let mut kn = vec![false; nr];
        let mut mn = vec![false; nr];
        let mut dn = vec![false; nr];
        // SAFETY: `CStrCell` is POD.
        let mut s: Vec<CStrCell> = vec![unsafe { zeroed() }; nr];
        // SAFETY: granule readers return `SiftStatus`.
        unsafe {
            check_st(
                sift_rs_granule_tids_head(&v, nr as c_int, tids2.as_mut_ptr(), &mut eb),
                &eb,
            )?;
            check_st(
                sift_rs_granule_ints(&v, 0, k.as_mut_ptr(), kn.as_mut_ptr(), &mut eb),
                &eb,
            )?;
            check_st(
                sift_rs_granule_strs_range(&v, 1, 0, nr as c_int, true, s.as_mut_ptr(), &mut eb),
                &eb,
            )?;
            check_st(
                sift_rs_granule_ints(&v, 2, m.as_mut_ptr(), mn.as_mut_ptr(), &mut eb),
                &eb,
            )?;
            check_st(
                sift_rs_granule_ints(&v, 3, dm.as_mut_ptr(), dn.as_mut_ptr(), &mut eb),
                &eb,
            )?;
        }
        // SAFETY: `tids_ptr` has `nr` entries.
        let tids = unsafe { slice::from_raw_parts(tids_ptr, nr) };
        for r in 0..nr {
            let idx = k[r] - base;
            let (em, emn, ed, _edn, es, esn) = gen_row(mode, k[r]);
            let str_bad = s[r].isnull != esn
                || (!esn
                    && (s[r].len as usize != es.len()
                        || unsafe {
                            // SAFETY: `s[r].p` has `s[r].len` valid bytes.
                            slice::from_raw_parts(s[r].p.cast::<u8>(), s[r].len as usize)
                                != es.as_bytes()
                        }));
            let is_bad = tids[r] != tids2[r]
                || tids[r] != make_tid(tid_base, idx as i32)
                || kn[r]
                || idx < 0
                || idx >= d.nrows as i64
                || mn[r] != emn
                || (!emn && m[r] != em)
                || dm[r] != ed
                || str_bad
                || (g as usize) * SIFT_GRANULE_ROWS + r != idx as usize;
            bad += u64::from(is_bad);
            rows += 1;
        }
        if g == 0 {
            for (c, cr) in granule_chunk_refs(&v, 256).iter().enumerate() {
                if c > 0 {
                    encs.push(',');
                }
                encs.push_str(enc_label(cr.enc));
            }
        }
    }
    SqlRet::text(&format!("granules={ng} rows={rows} bad={bad} enc0={encs}"))
}

pub use super::reclaim_tests::*;
