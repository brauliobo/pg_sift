//! Pure-Rust tail-shrink relocation (preserving commit `53bbca638c`) and
//! build-scan / storage / commit / readiness runtime orchestration
//! (replaces 100% of `src/host_pg/f2_scope_pg_tail.c` and
//! `src/host_pg/f2_scope_pg_storage.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use std::collections::HashSet;

use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::preagg::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::cfg_hooks::{sift_rs_f2b_cow_dir_any_moved, sift_rs_f2b_cow_dir_patch_headers};
use super::chunk_cow::{CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_encode, sift_rs_f2b_cow_open};
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{
    sift_host_pg_mcxt_delete, sift_pg_manifest_new_gen, sift_pg_mcxt_switch, sift_pg_part_open,
    sift_pg_part_open_desc, sift_pg_part_read_sec, sift_pg_part_section,
};
use super::scan_storage::sift_rs_f2b_write_sections;
use super::store_structs::{
    CSiftExtent, CSiftPart, CSiftPartMove, CSiftSecInput, sift_pg_col_meta_high_water,
    sift_pg_derived_get, sift_pg_derived_ledger_account_part, sift_pg_derived_ledger_write_below,
    sift_pg_derived_move_idle_tail, sift_pg_derived_part_hi_block,
    sift_pg_derived_part_touches_tail, sift_pg_derived_tail_cut, sift_pg_derived_tail_take_extents,
    sift_pg_fsm_alloc_below, sift_pg_fsm_meta_move_set, sift_pg_fsm_move_meta_below,
    sift_pg_fsm_release, sift_pg_part_move_tail_guarded, sift_pg_read_next_fxid,
    sift_pg_tail_blocks_from, sift_pg_tail_write_below_cut, sift_pg_uncommitted_abort_quiet,
    sift_pg_uncommitted_track_extents, sift_pg_uncommitted_track_part_guard,
};

#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_COW_DIR;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_HDR;
const SIFT_TAIL_SHRINK_MIN_BLOCKS: u32 = 4;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_FSM_META_SLAB;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_TAIL_MAX_PIECES;

/* ---- 1. Tail relocation (replaces f2_scope_pg_tail.c, preserves 53bbca638c!) ---- */

struct CMove {
    gen_id: u64,
    nh: u32,
    p: *const c_void,
    mv: CSiftPartMove,
}

#[repr(C)]
struct RWrArg {
    ix: *mut c_void,
    secs: *const CSiftSecInput,
    ns: i32,
    gen_id: u64,
    nr: u32,
    nd: *mut CSiftPartDesc,
}

unsafe extern "C" fn rw_cb(a: *mut c_void) {
    let w = unsafe { &*a.cast::<RWrArg>() };
    let mut rf = CSiftManifestScopeRef::default();
    unsafe {
        pg_rs_call(w.ix, |eb| {
            sift_rs_f2b_write_sections(
                w.ix,
                0,
                w.secs.cast(),
                w.ns,
                w.gen_id,
                w.nr,
                w.nd.cast(),
                &mut rf,
                eb,
            )
        });
    }
}

fn raise_cut(p: *const c_void, hw: u32, cut: &mut u32) -> bool {
    let hi = unsafe { sift_pg_derived_part_hi_block(p) };
    if hi > *cut {
        if hi >= hw {
            return false;
        }
        *cut = hi;
    }
    true
}

fn collect_chunk(
    p_ptr: *const c_void,
    sg: u64,
    hw: u32,
    cut: &mut u32,
    ch: &mut Vec<CMove>,
) -> bool {
    let p = unsafe { &*p_ptr.cast::<CSiftPart>() };
    if p.is_packed || !p.remote.is_null() || (sg != 0 && p.hdr.part_gen >= sg) {
        return raise_cut(p_ptr, hw, cut);
    }
    if unsafe { sift_pg_derived_part_touches_tail(p_ptr, *cut, ptr::null_mut()) } {
        ch.push(CMove {
            gen_id: p.hdr.part_gen,
            nh: p.header_blk,
            p: p_ptr,
            mv: CSiftPartMove::default(),
        });
    }
    true
}

pub(crate) unsafe fn sift_f2b_hook_relocate_tail_run(
    ix: *mut c_void,
    prev_ptr: *const c_void,
    guard: *mut c_void,
    sg: u64,
    moved_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *moved_out = false };
    let prev = unsafe { &*prev_ptr.cast::<SiftDerivedLedger>() };
    let mut has_cow = false;
    for i in 0..prev.n {
        let mut r: SiftDerivedRecord = unsafe { core::mem::zeroed() };
        let st = unsafe { sift_pg_derived_get(prev, i, &mut r, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if r.link.derived_gen != 0 {
            let mut pt: *mut c_void = ptr::null_mut();
            let st =
                unsafe { sift_pg_part_open_desc(ix, (&raw const r.part).cast(), 0, &mut pt, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            if !unsafe { sift_pg_part_section(pt, SEC_SCOPE_COW_DIR) }.is_null() {
                has_cow = true;
                break;
            }
        }
    }
    if !has_cow {
        return unsafe { sift_pg_derived_move_idle_tail(ix, prev, guard, sg, moved_out, err) };
    }
    let hw = unsafe { sift_pg_col_meta_high_water(ix) };
    let dm = prev.nblocks.max(1) as u32;
    let (cx, old_cx) =
        match unsafe { super::pg_leaf::enter_temp_mcxt(c"sift scope tail relocate".as_ptr(), err) }
        {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut moved = false;
    let st = unsafe { relocate_tail_in_cx(ix, prev, guard, sg, hw, dm, &mut moved, err) };
    let _ = unsafe { sift_pg_mcxt_switch(old_cx) };
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
    if st == SiftStatus::Ok {
        unsafe { *moved_out = moved };
    }
    st
}

#[allow(clippy::too_many_arguments)]
unsafe fn relocate_tail_in_cx(
    ix: *mut c_void,
    prev: &SiftDerivedLedger,
    guard: *mut c_void,
    sg: u64,
    hw: u32,
    dm: u32,
    moved_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cut = 0u32;
    let mut ok_cut = false;
    let st = unsafe { sift_pg_derived_tail_cut(ix, prev, hw, &mut cut, &mut ok_cut, err) };
    if st != SiftStatus::Ok || !ok_cut {
        return st;
    }
    let mut nx: SiftDerivedLedger = unsafe { ptr::read(prev) };
    let mut recs =
        vec![unsafe { core::mem::zeroed::<SiftDerivedRecord>() }; prev.n.max(0) as usize];
    for (i, r) in recs.iter_mut().enumerate() {
        let st = unsafe { sift_pg_derived_get(prev, i as i32, r, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    nx.records = if recs.is_empty() {
        ptr::null_mut()
    } else {
        recs.as_mut_ptr()
    };
    nx.input = ptr::null_mut();
    let mut ch: Vec<CMove> = Vec::new();
    let mut seen: HashSet<u64> = HashSet::with_capacity(32);
    for rec in &recs {
        if !ok_cut {
            break;
        }
        if rec.link.derived_gen == 0 {
            continue;
        }
        let mut rt_ptr: *mut c_void = ptr::null_mut();
        let st = unsafe {
            sift_pg_part_open_desc(ix, (&raw const rec.part).cast(), 0, &mut rt_ptr, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let rt = unsafe { &*rt_ptr.cast::<CSiftPart>() };
        if unsafe { sift_pg_part_section(rt_ptr, SEC_SCOPE_COW_DIR) }.is_null() {
            if seen.insert(rt.hdr.part_gen) {
                ok_cut = collect_chunk(rt_ptr, sg, hw, &mut cut, &mut ch);
            }
        } else if rt.is_packed || !rt.remote.is_null() {
            ok_cut = raise_cut(rt_ptr, hw, &mut cut);
        } else {
            let hdr_sec = unsafe { sift_pg_part_section(rt_ptr, SEC_SCOPE_HDR) };
            let mut dir_ptr: *const CScopeCowDir = ptr::null();
            let st = unsafe { sift_rs_f2b_cow_open(ix, rt_ptr, hdr_sec.cast(), &mut dir_ptr, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let dir_n = unsafe { (*dir_ptr).n } as usize;
            let spans =
                unsafe { slice::from_raw_parts(dir_ptr.add(1).cast::<CScopeCowSpan>(), dir_n) };
            for sp in spans {
                if !ok_cut {
                    break;
                }
                if sp.header_blk != INVALID_BLOCK_NUMBER && seen.insert(sp.part_gen) {
                    let mut cp: *mut c_void = ptr::null_mut();
                    let st = unsafe {
                        sift_pg_part_open(ix, sp.header_blk, sp.part_gen, 0, &mut cp, err)
                    };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    ok_cut = collect_chunk(cp, sg, hw, &mut cut, &mut ch);
                }
            }
        }
    }
    if !(ok_cut && cut < hw && hw - cut >= SIFT_TAIL_SHRINK_MIN_BLOCKS) {
        return SiftStatus::Ok;
    }
    // Commit 53bbca638c: ALWAYS check prev->blocks[i] >= cut unconditionally (not gated on sg == 0).
    let mut any = false;
    if prev.nblocks > 0 && !prev.blocks.is_null() {
        let blks = unsafe { slice::from_raw_parts(prev.blocks, prev.nblocks as usize) };
        if blks.iter().any(|&b| b >= cut) {
            any = true;
        }
    }
    let pm = unsafe { sift_fsm_meta_move_set_wrap(ix) };
    let res = unsafe {
        relocate_tail_exec(
            ix, prev, &mut nx, &mut recs, guard, cut, dm, pm, &mut ch, &mut seen, any, moved_out,
            err,
        )
    };
    let _ = unsafe { sift_fsm_meta_move_set_wrap(pm) };
    res
}

#[inline]
unsafe fn sift_fsm_meta_move_set_wrap(rel: *mut c_void) -> *mut c_void {
    unsafe { sift_pg_fsm_meta_move_set(rel) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn relocate_tail_exec(
    ix: *mut c_void,
    prev: &SiftDerivedLedger,
    nx: &mut SiftDerivedLedger,
    recs: &mut [SiftDerivedRecord],
    guard: *mut c_void,
    cut: u32,
    dm: u32,
    pm: *mut c_void,
    ch: &mut Vec<CMove>,
    seen: &mut HashSet<u64>,
    mut any: bool,
    moved_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wd = 0u64;
    let mut wm = dm + 1;
    let mut kept = 0usize;
    for i in 0..ch.len() {
        let mut pw = 0u64;
        if unsafe { sift_pg_derived_part_touches_tail(ch[i].p, cut, &mut pw) } {
            if kept != i {
                ch.swap(kept, i);
            }
            wd += pw;
            wm += 1 + (unsafe { (*ch[kept].p.cast::<CSiftPart>()).nextlist_pages } as u32);
            kept += 1;
        }
    }
    ch.truncate(kept);
    let mgens: Vec<u64> = ch.iter().map(|c| c.gen_id).collect();
    for rec in recs.iter() {
        if rec.link.derived_gen == 0 {
            continue;
        }
        let mut rt_ptr: *mut c_void = ptr::null_mut();
        let st = unsafe {
            sift_pg_part_open_desc(ix, (&raw const rec.part).cast(), 0, &mut rt_ptr, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut rpw = 0u64;
        if unsafe { sift_pg_part_section(rt_ptr, SEC_SCOPE_COW_DIR) }.is_null()
            || !unsafe { sift_pg_derived_part_touches_tail(rt_ptr, cut, &mut rpw) }
        {
            continue;
        }
        any = true;
        let hdr_sec = unsafe { sift_pg_part_section(rt_ptr, SEC_SCOPE_HDR) };
        let mut dir_ptr: *const CScopeCowDir = ptr::null();
        let st = unsafe { sift_rs_f2b_cow_open(ix, rt_ptr, hdr_sec.cast(), &mut dir_ptr, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let dir_n = unsafe { (*dir_ptr).n } as usize;
        let spans = unsafe { slice::from_raw_parts(dir_ptr.add(1).cast::<CScopeCowSpan>(), dir_n) };
        let sgens: Vec<u64> = spans.iter().map(|s| s.part_gen).collect();
        let cm = unsafe {
            sift_rs_f2b_cow_dir_any_moved(
                sgens.as_ptr(),
                sgens.len() as u32,
                mgens.as_ptr(),
                mgens.len() as u32,
            )
        };
        let rt = unsafe { &*rt_ptr.cast::<CSiftPart>() };
        if !cm && seen.insert(rt.hdr.part_gen) {
            ch.push(CMove {
                gen_id: rt.hdr.part_gen,
                nh: rt.header_blk,
                p: rt_ptr,
                mv: CSiftPartMove::default(),
            });
            wd += rpw;
            wm += 1 + (rt.nextlist_pages as u32);
        }
    }
    if !(any || !ch.is_empty()) || wm > SIFT_FSM_META_SLAB {
        return SiftStatus::Ok;
    }
    let mut to: Vec<CSiftExtent> = Vec::new();
    let mut nto = 0i32;
    if wd > 0 {
        let mx = wd.min(SIFT_TAIL_MAX_PIECES) as usize;
        to.resize(mx, CSiftExtent::default());
        let st = unsafe {
            sift_pg_fsm_alloc_below(ix, wd, cut, to.as_mut_ptr(), mx as i32, &mut nto, err)
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if nto > 0 {
            let st = unsafe { sift_pg_uncommitted_track_extents(guard, to.as_ptr(), nto, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    let mut meta_ok = false;
    if wd == 0 || nto > 0 {
        let st = unsafe { sift_pg_fsm_move_meta_below(ix, cut, wm, &mut meta_ok, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if !meta_ok {
        if nto > 0 {
            unsafe { sift_pg_uncommitted_abort_quiet(guard) };
        }
        return SiftStatus::Ok;
    }
    let (mut ta, mut tu) = (0i32, 0u32);
    let mut mvg = Vec::with_capacity(ch.len());
    let mut mvb = Vec::with_capacity(ch.len());
    for c in ch.iter_mut() {
        let part = unsafe { &*c.p.cast::<CSiftPart>() };
        let pw = unsafe { sift_pg_tail_blocks_from(part.extents, part.hdr.total_extents, cut) };
        let mut pt: *mut CSiftExtent = ptr::null_mut();
        let mut pn = 0i32;
        let st = unsafe {
            sift_pg_derived_tail_take_extents(
                to.as_ptr(),
                nto,
                &mut ta,
                &mut tu,
                pw,
                &mut pt,
                &mut pn,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let st =
            unsafe { sift_pg_part_move_tail_guarded(ix, c.p, cut, pt, pn, guard, &mut c.mv, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        c.nh = c.mv.header_blk;
        mvg.push(c.gen_id);
        mvb.push(c.nh);
    }
    for r in recs.iter_mut() {
        if r.link.derived_gen == 0 {
            continue;
        }
        let _ = unsafe {
            sift_rs_f2b_cow_dir_patch_headers(
                &r.part.part_gen,
                &mut r.part.header_blk,
                1,
                mvg.as_ptr(),
                mvb.as_ptr(),
                mvg.len() as u32,
            )
        };
        let mut rt_ptr: *mut c_void = ptr::null_mut();
        let st =
            unsafe { sift_pg_part_open_desc(ix, (&raw const r.part).cast(), 0, &mut rt_ptr, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if unsafe { sift_pg_part_section(rt_ptr, SEC_SCOPE_COW_DIR) }.is_null() {
            continue;
        }
        let hdr_sec = unsafe { sift_pg_part_section(rt_ptr, SEC_SCOPE_HDR) };
        let mut od_ptr: *const CScopeCowDir = ptr::null();
        let st = unsafe { sift_rs_f2b_cow_open(ix, rt_ptr, hdr_sec.cast(), &mut od_ptr, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let nd_n = unsafe { (*od_ptr).n } as usize;
        let ds = size_of::<CScopeCowDir>() + nd_n * size_of::<CScopeCowSpan>();
        let nd_raw = unsafe { crate::f2::scope::store::common::host_alloc_cur(ds, false, err) };
        if nd_raw.is_null() {
            return SiftStatus::ErrOom;
        }
        unsafe { ptr::copy_nonoverlapping(od_ptr.cast::<u8>(), nd_raw.cast::<u8>(), ds) };
        let nd = nd_raw.cast::<CScopeCowDir>();
        let nd_spans =
            unsafe { slice::from_raw_parts_mut(nd.add(1).cast::<CScopeCowSpan>(), nd_n) };
        let sgens: Vec<u64> = nd_spans.iter().map(|s| s.part_gen).collect();
        let mut sblks: Vec<u32> = nd_spans.iter().map(|s| s.header_blk).collect();
        let chg = unsafe {
            sift_rs_f2b_cow_dir_patch_headers(
                sgens.as_ptr(),
                sblks.as_mut_ptr(),
                nd_n as u32,
                mvg.as_ptr(),
                mvb.as_ptr(),
                mvg.len() as u32,
            )
        };
        if chg {
            for (sp, &blk) in nd_spans.iter_mut().zip(sblks.iter()) {
                sp.header_blk = blk;
            }
        }
        if chg || unsafe { sift_pg_derived_part_touches_tail(rt_ptr, cut, ptr::null_mut()) } {
            let mut hl = 0u64;
            let mut hdata: *mut core::ffi::c_char = ptr::null_mut();
            let st = unsafe {
                sift_pg_part_read_sec(ix, rt_ptr, SEC_SCOPE_HDR, &mut hl, &mut hdata, err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut enc_len = 0u64;
            let mut enc_data: *mut c_void = ptr::null_mut();
            let st = unsafe { sift_rs_f2b_cow_encode(nd, &mut enc_len, &mut enc_data, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let secs = [
                CSiftSecInput::from_bytes(SEC_SCOPE_HDR, hdata.cast(), hl),
                CSiftSecInput::from_bytes(SEC_SCOPE_COW_DIR, enc_data, enc_len),
            ];
            let st = unsafe { sift_pg_derived_ledger_account_part(nx, r, false, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let _ = unsafe { sift_fsm_meta_move_set_wrap(pm) };
            let mut ng = 0u64;
            let st = unsafe { sift_pg_manifest_new_gen(ix, 1, &mut ng, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let rt = unsafe { &*rt_ptr.cast::<CSiftPart>() };
            let rw = if unsafe { sift_pg_derived_part_touches_tail(rt_ptr, cut, ptr::null_mut()) } {
                let tb = unsafe { sift_pg_tail_blocks_from(rt.extents, rt.hdr.total_extents, 0) };
                tb.max((hl + enc_len).div_ceil(BLCKSZ as u64))
            } else {
                0
            };
            let mut ndesc: CSiftPartDesc = unsafe { core::mem::zeroed() };
            let mut w = RWrArg {
                ix,
                secs: secs.as_ptr(),
                ns: 2,
                gen_id: ng,
                nr: rt.hdr.nrows as u32,
                nd: &mut ndesc,
            };
            let st = unsafe {
                sift_pg_tail_write_below_cut(ix, rw, cut, guard, rw_cb, (&raw mut w).cast(), err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe {
                sift_pg_uncommitted_track_part_guard(guard, (&raw const ndesc).cast(), err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            r.link.derived_gen = ng;
            let _ = unsafe { sift_fsm_meta_move_set_wrap(ix) };
            unsafe {
                ptr::copy_nonoverlapping(
                    (&raw const ndesc).cast::<u8>(),
                    (&raw mut r.part).cast::<u8>(),
                    size_of::<CSiftPartDesc>(),
                );
            }
            let st = unsafe { sift_pg_derived_ledger_account_part(nx, r, true, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    let st = unsafe { sift_pg_derived_ledger_write_below(ix, nx, prev, guard, cut, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let hz = unsafe { sift_pg_read_next_fxid() };
    for c in ch.iter() {
        let st = unsafe { sift_pg_fsm_release(ix, c.mv.freed, c.mv.nfreed, hz, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    *moved_out = true;
    SiftStatus::Ok
}
