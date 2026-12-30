use super::INVALID_BLOCK_NUMBER;
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{
    sift_pg_manifest_new_gen, sift_pg_mcxt_switch, sift_pg_part_open, sift_pg_part_open_desc,
    sift_pg_part_read_sec, sift_pg_part_section,
};
use super::scan_storage::sift_rs_f2b_write_sections;
use crate::f2::consts::{
    SEC_SCOPE_COW_DIR, SEC_SCOPE_HDR, SIFT_FSM_META_SLAB, SIFT_TAIL_MAX_PIECES,
    SIFT_TAIL_MOVE_BLOCKS, SIFT_TAIL_SHRINK_MIN_BLOCKS,
};
use crate::f2::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::scope::store::cfg::hooks::{
    sift_rs_f2b_cow_dir_any_moved, sift_rs_f2b_cow_dir_patch_headers,
};
use crate::scope::store::chunk::cow::{
    CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_encode, sift_rs_f2b_cow_open,
};
use crate::scope::store::types::{
    CSecInput, CSiftExtent, CSiftPartMove, sift_pg_col_meta_high_water, sift_pg_derived_get,
    sift_pg_derived_ledger_account_part, sift_pg_derived_ledger_write_below,
    sift_pg_derived_move_idle_tail, sift_pg_derived_part_hi_block,
    sift_pg_derived_part_touches_tail, sift_pg_derived_tail_cut, sift_pg_derived_tail_take_extents,
    sift_pg_fsm_alloc_below, sift_pg_fsm_meta_move_set, sift_pg_fsm_move_meta_below,
    sift_pg_fsm_release, sift_pg_part_move_tail_guarded, sift_pg_read_next_fxid,
    sift_pg_tail_blocks_from, sift_pg_tail_write_below_cut, sift_pg_uncommitted_abort_quiet,
    sift_pg_uncommitted_track_extents, sift_pg_uncommitted_track_part_guard,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use std::collections::HashSet;

struct CMove {
    gen_id: u64,
    nh: u32,
    p: *const sift_pg_col::host::types::CSiftPart,
    mv: CSiftPartMove,
}

#[repr(C)]
struct RWrArg {
    ix: *mut c_void,
    secs: *const CSecInput,
    ns: i32,
    gen_id: u64,
    nr: u32,
    nd: *mut CSiftPartDesc,
}

unsafe extern "C" fn rw_cb(a: *mut c_void) {
    let w = unsafe { &*a.cast::<RWrArg>() };
    let mut rf = CSiftManifestScopeRef::default();
    unsafe {
        crate::pg_try_fn(w.ix.cast(), || {
            sift_rs_f2b_write_sections(w.ix.cast(), 0, w.secs, w.ns, w.gen_id, w.nr, w.nd, &mut rf)
        });
    }
}

fn raise_cut(p: *const sift_pg_col::host::types::CSiftPart, hw: u32, cut: &mut u32) -> bool {
    let hi = unsafe { sift_pg_derived_part_hi_block(p) };
    if hi > *cut {
        if hi >= hw {
            return false;
        }
        *cut = hi;
    }
    true
}

unsafe fn open_part_desc<T>(
    ix: *mut sift_abi::HostRel,
    part: *const T,
) -> Result<*mut sift_pg_col::host::types::CSiftPart, SiftError> {
    let mut rt_ptr = ptr::null_mut();
    unsafe { sift_pg_part_open_desc(ix.cast(), part.cast(), 0, &mut rt_ptr) }?;
    Ok(rt_ptr)
}

#[inline]
unsafe fn open_cow_dir(
    ix: *mut sift_abi::HostRel,
    rt_ptr: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<*const CScopeCowDir, SiftError> {
    unsafe {
        let hdr_sec = sift_pg_part_section(rt_ptr, SEC_SCOPE_HDR);
        let mut dir_ptr = ptr::null();
        sift_rs_f2b_cow_open(ix.cast(), rt_ptr, hdr_sec.cast(), &mut dir_ptr)?;
        Ok(dir_ptr)
    }
}

fn collect_chunk(
    p_ptr: *const sift_pg_col::host::types::CSiftPart,
    sg: u64,
    hw: u32,
    cut: &mut u32,
    ch: &mut Vec<CMove>,
) -> bool {
    let p = unsafe { &*p_ptr };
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
    ix: *mut sift_abi::HostRel,
    prev_ptr: *const SiftDerivedLedger,
    guard: *mut sift_abi::HostBuildGuard,
    sg: u64,
    moved_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *moved_out = false;
        let prev = &*prev_ptr.cast::<SiftDerivedLedger>();
        let mut has_cow = false;
        for i in 0..prev.n {
            let mut r = SiftDerivedRecord::default();
            sift_pg_derived_get(prev, i, &mut r)?;
            if r.link.derived_gen != 0 {
                let pt = open_part_desc(ix, &raw const r.part)?;
                if !sift_pg_part_section(pt, SEC_SCOPE_COW_DIR).is_null() {
                    has_cow = true;
                    break;
                }
            }
        }
        if !has_cow {
            return sift_pg_derived_move_idle_tail(ix, prev, guard, sg, moved_out);
        }
        let hw = sift_pg_col_meta_high_water(ix.cast());
        let dm = prev.nblocks.max(1) as u32;
        let (cx, old_cx) = super::pg_leaf::enter_temp_mcxt(c"sift scope tail relocate".as_ptr())?;
        let mut moved = false;
        let st = relocate_tail_in_cx(ix, prev, guard, sg, hw, dm, &mut moved);
        let _ = sift_pg_mcxt_switch(old_cx.cast());
        sift_pg_base::pg::mcxt::pg_mcxt_delete(cx.cast());
        st?;
        *moved_out = moved;
        Ok(())
    }
}

unsafe fn relocate_tail_in_cx(
    ix: *mut sift_abi::HostRel,
    prev: &SiftDerivedLedger,
    guard: *mut sift_abi::HostBuildGuard,
    sg: u64,
    hw: u32,
    dm: u32,
    moved_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut cut = 0u32;
        let mut ok_cut = false;
        sift_pg_derived_tail_cut(ix, prev, hw, &mut cut, &mut ok_cut)?;
        if !ok_cut {
            return Ok(());
        }
        let mut nx: SiftDerivedLedger = ptr::read(prev);
        let mut recs = vec![
            <SiftDerivedRecord as sift_pg_base::zero::FromZeros>::new_zeroed();
            prev.n.max(0) as usize
        ];
        for (i, r) in recs.iter_mut().enumerate() {
            sift_pg_derived_get(prev, i as i32, r)?;
        }
        nx.records = crate::nullable_mut(&mut recs);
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
            let rt_ptr = open_part_desc(ix, &raw const rec.part)?;
            let rt = &*rt_ptr;
            if sift_pg_part_section(rt_ptr, SEC_SCOPE_COW_DIR).is_null() {
                if seen.insert(rt.hdr.part_gen) {
                    ok_cut = collect_chunk(rt_ptr, sg, hw, &mut cut, &mut ch);
                }
            } else if rt.is_packed || !rt.remote.is_null() {
                ok_cut = raise_cut(rt_ptr, hw, &mut cut);
            } else {
                let dir_ptr = open_cow_dir(ix, rt_ptr)?;
                let dir_n = (*dir_ptr).n as usize;
                let spans = {
                    let ptr: *const CScopeCowSpan = dir_ptr.add(1).cast();
                    opt_slice(ptr, dir_n)
                };
                for sp in spans {
                    if !ok_cut {
                        break;
                    }
                    if sp.header_blk != INVALID_BLOCK_NUMBER && seen.insert(sp.part_gen) {
                        let mut cp = ptr::null_mut();
                        sift_pg_part_open(ix.cast(), sp.header_blk, sp.part_gen, 0, &mut cp)?;
                        ok_cut = collect_chunk(cp, sg, hw, &mut cut, &mut ch);
                    }
                }
            }
        }
        if !(ok_cut && cut < hw && hw - cut >= SIFT_TAIL_SHRINK_MIN_BLOCKS as u32) {
            return Ok(());
        }
        let pm = sift_fsm_meta_move_set_wrap(ix.cast());
        let res = relocate_tail_exec(
            ix.cast(),
            prev,
            &mut nx,
            &mut recs,
            guard.cast(),
            cut,
            hw,
            dm,
            pm.cast(),
            &mut ch,
            &mut seen,
            moved_out,
        );
        let _ = sift_fsm_meta_move_set_wrap(pm.cast());
        res
    }
}

use self::sift_pg_fsm_meta_move_set as sift_fsm_meta_move_set_wrap;

unsafe fn relocate_tail_exec(
    ix: *mut sift_abi::HostRel,
    prev: &SiftDerivedLedger,
    nx: &mut SiftDerivedLedger,
    recs: &mut [SiftDerivedRecord],
    guard: *mut sift_abi::HostBuildGuard,
    mut cut: u32,
    hw: u32,
    dm: u32,
    pm: *mut c_void,
    ch: &mut Vec<CMove>,
    seen: &mut HashSet<u64>,
    moved_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let span_cut = hw.saturating_sub(SIFT_TAIL_MOVE_BLOCKS as u32);
        let (mut wd, mut wm) = (0u64, 0u32);
        let mut ready = false;
        for _attempt in 0..16 {
            let mut any = prev.nblocks > 0
                && !prev.blocks.is_null()
                && opt_slice(prev.blocks, prev.nblocks.max(0) as usize)
                    .iter()
                    .any(|&b| b >= cut);
            wd = 0;
            wm = dm + 1;
            let mut kept = 0usize;
            for i in 0..ch.len() {
                let mut pw = 0u64;
                if sift_pg_derived_part_touches_tail(ch[i].p, cut, &mut pw) {
                    if kept != i {
                        ch.swap(kept, i);
                    }
                    wd += pw;
                    wm += 1 + ((*ch[kept].p).nextlist_pages as u32);
                    kept += 1;
                }
            }
            ch.truncate(kept);
            let mgens: Vec<u64> = ch.iter().map(|c| c.gen_id).collect();
            let mut extra_roots: Vec<CMove> = Vec::new();
            let mut root_seen: HashSet<u64> = HashSet::new();
            for rec in recs.iter() {
                if rec.link.derived_gen == 0 {
                    continue;
                }
                let rt_ptr = open_part_desc(ix, &raw const rec.part)?;
                let mut rpw = 0u64;
                if sift_pg_part_section(rt_ptr, SEC_SCOPE_COW_DIR).is_null()
                    || !sift_pg_derived_part_touches_tail(rt_ptr, cut, &mut rpw)
                {
                    continue;
                }
                any = true;
                let dir_ptr = open_cow_dir(ix, rt_ptr)?;
                let dir_n = (*dir_ptr).n as usize;
                let spans = {
                    let ptr: *const CScopeCowSpan = dir_ptr.add(1).cast();
                    opt_slice(ptr, dir_n)
                };
                let sgens: Vec<u64> = spans.iter().map(|s| s.part_gen).collect();
                let cm = sift_rs_f2b_cow_dir_any_moved(&sgens, &mgens);
                let rt = &*rt_ptr;
                if !cm
                    && !seen.contains(&rt.hdr.part_gen)
                    && root_seen.insert(rt.hdr.part_gen)
                {
                    extra_roots.push(CMove {
                        gen_id: rt.hdr.part_gen,
                        nh: rt.header_blk,
                        p: rt_ptr,
                        mv: CSiftPartMove::default(),
                    });
                    wd += rpw;
                    wm += 1 + (rt.nextlist_pages as u32);
                }
            }
            if !(any || !ch.is_empty() || !extra_roots.is_empty()) {
                return Ok(());
            }
            if wm > SIFT_FSM_META_SLAB {
                if let Some(next_cut) = sift_f2_derived::dir_codec::next_tail_shrink_cut(
                    cut,
                    span_cut,
                    hw,
                    SIFT_TAIL_SHRINK_MIN_BLOCKS as u32,
                ) {
                    cut = next_cut;
                    continue;
                }
            }
            for c in extra_roots {
                seen.insert(c.gen_id);
                ch.push(c);
            }
            ready = true;
            break;
        }
        if !ready {
            return Ok(());
        }
        let mut to: Vec<CSiftExtent> = Vec::new();
        let mut nto = 0i32;
        if wd > 0 {
            let mx = wd.min(SIFT_TAIL_MAX_PIECES) as usize;
            to.resize(mx, CSiftExtent::default());
            sift_pg_fsm_alloc_below(ix.cast(), wd, cut, to.as_mut_ptr(), mx as i32, &mut nto)?;
            if nto > 0 {
                sift_pg_uncommitted_track_extents(guard, to.as_ptr(), nto)?;
            }
        }
        let mut meta_ok = false;
        if wd == 0 || nto > 0 {
            meta_ok = true;
            let mut done = 0u32;
            while done < wm {
                done = done.saturating_add(SIFT_FSM_META_SLAB).min(wm);
                sift_pg_fsm_move_meta_below(ix.cast(), cut, done, &mut meta_ok)?;
                if !meta_ok {
                    break;
                }
            }
        }
        if !meta_ok {
            if nto > 0 {
                sift_pg_uncommitted_abort_quiet(guard);
            }
            return Ok(());
        }
        let (mut ta, mut tu) = (0i32, 0u32);
        let mut mvg = Vec::with_capacity(ch.len());
        let mut mvb = Vec::with_capacity(ch.len());
        for c in ch.iter_mut() {
            let part = &*c.p;
            let pw = sift_pg_tail_blocks_from(part.extents, part.hdr.total_extents, cut);
            let mut pt = ptr::null_mut();
            let mut pn = 0i32;
            sift_pg_derived_tail_take_extents(
                to.as_ptr(),
                nto,
                &mut ta,
                &mut tu,
                pw,
                &mut pt,
                &mut pn,
            )?;
            sift_pg_part_move_tail_guarded(ix.cast(), c.p, cut, pt, pn, guard, &mut c.mv)?;
            c.nh = c.mv.header_blk;
            mvg.push(c.gen_id);
            mvb.push(c.nh);
        }
        for r in recs.iter_mut() {
            if r.link.derived_gen == 0 {
                continue;
            }
            let _ = sift_rs_f2b_cow_dir_patch_headers(
                &r.part.part_gen,
                &mut r.part.header_blk,
                1,
                &mvg,
                opt_slice(mvb.as_ptr(), mvg.len()),
            );
            let rt_ptr = open_part_desc(ix, &raw const r.part)?;
            if sift_pg_part_section(rt_ptr, SEC_SCOPE_COW_DIR).is_null() {
                continue;
            }
            let od_ptr = open_cow_dir(ix, rt_ptr)?;
            let nd_n = (*od_ptr).n as usize;
            let ds = size_of::<CScopeCowDir>() + nd_n * size_of::<CScopeCowSpan>();
            let mut nd_raw = ptr::null_mut();
            crate::call_host_ptr(|err| {
                nd_raw = crate::f2::scope::store::common::host_alloc_cur(ds, false, err);
                if nd_raw.is_null() {
                    SiftStatus::ErrOom
                } else {
                    SiftStatus::Ok
                }
            })?;
            sift_pg_base::guard::copy_opt(od_ptr.cast::<u8>(), nd_raw.cast::<u8>(), ds);
            let nd = nd_raw.cast::<CScopeCowDir>();
            let nd_spans = {
                let ptr: *mut CScopeCowSpan = nd.add(1).cast();
                sift_pg_base::guard::opt_slice_mut(ptr, nd_n)
            };
            let sgens: Vec<u64> = nd_spans.iter().map(|s| s.part_gen).collect();
            let mut sblks: Vec<u32> = nd_spans.iter().map(|s| s.header_blk).collect();
            let chg = sift_rs_f2b_cow_dir_patch_headers(
                sgens.as_ptr(),
                sblks.as_mut_ptr(),
                nd_n as u32,
                &mvg,
                opt_slice(mvb.as_ptr(), mvg.len()),
            );
            if chg {
                for (sp, &blk) in nd_spans.iter_mut().zip(sblks.iter()) {
                    sp.header_blk = blk;
                }
            }
            if chg || sift_pg_derived_part_touches_tail(rt_ptr, cut, ptr::null_mut()) {
                let mut hl = 0u64;
                let mut hdata = ptr::null_mut();
                sift_pg_part_read_sec(ix.cast(), rt_ptr, SEC_SCOPE_HDR, &mut hl, &mut hdata)?;
                let mut enc_len = 0u64;
                let mut enc_data = ptr::null_mut();
                sift_rs_f2b_cow_encode(nd, &mut enc_len, &mut enc_data)?;
                let secs = [
                    CSecInput::from_bytes(SEC_SCOPE_HDR, hdata.cast(), hl),
                    CSecInput::from_bytes(SEC_SCOPE_COW_DIR, enc_data.cast(), enc_len),
                ];
                sift_pg_derived_ledger_account_part(nx, r, false)?;
                let _ = sift_fsm_meta_move_set_wrap(pm.cast());
                let mut ng = 0u64;
                sift_pg_manifest_new_gen(ix.cast(), 1, &mut ng)?;
                let rt = &*rt_ptr;
                let rw = if sift_pg_derived_part_touches_tail(rt_ptr, cut, ptr::null_mut()) {
                    let tb = sift_pg_tail_blocks_from(rt.extents, rt.hdr.total_extents, 0);
                    tb.max((hl + enc_len).div_ceil(BLCKSZ as u64))
                } else {
                    0
                };
                let mut ndesc: CSiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut w = RWrArg {
                    ix: ix.cast(),
                    secs: secs.as_ptr(),
                    ns: 2,
                    gen_id: ng,
                    nr: rt.hdr.nrows as u32,
                    nd: &mut ndesc,
                };
                sift_pg_tail_write_below_cut(
                    ix.cast(),
                    rw,
                    cut,
                    guard,
                    rw_cb,
                    (&raw mut w).cast(),
                )?;
                sift_pg_uncommitted_track_part_guard(guard, (&raw const ndesc).cast())?;
                r.link.derived_gen = ng;
                let _ = sift_fsm_meta_move_set_wrap(ix.cast());
                sift_pg_base::guard::copy_opt(
                    (&raw const ndesc).cast::<u8>(),
                    (&raw mut r.part).cast::<u8>(),
                    size_of::<CSiftPartDesc>(),
                );
                sift_pg_derived_ledger_account_part(nx, r, true)?;
            }
        }
        sift_pg_derived_ledger_write_below(ix, nx, prev, guard, cut)?;
        let hz = sift_pg_read_next_fxid();
        for c in ch.iter() {
            sift_pg_fsm_release(ix.cast(), c.mv.freed, c.mv.nfreed, hz)?;
        }
        *moved_out = true;
        Ok(())
    }
}
