use crate::f2::manifest::{sift_r3_current_mcxt, try_alloc};
use crate::manifest::core_io::{
    SiftRsBlockWalkLostPoolArgs, sift_rs_block_walk_dedup, sift_rs_block_walk_lost_pool,
    sift_rs_block_walk_mark_pool,
};
use crate::manifest::core_walk_meta::{
    SiftRsBwWalkAllocatorArgs, SiftRsBwWalkChainArgs, SiftRsBwWalkPartdirArgs,
    SiftRsBwWalkPartlistArgs, sift_rs_bw_free_entries, sift_rs_bw_read_tail,
    sift_rs_bw_walk_allocator, sift_rs_bw_walk_chain, sift_rs_bw_walk_journal,
    sift_rs_bw_walk_partdir, sift_rs_bw_walk_partlist,
};
use crate::manifest::fsm::rt::read_root_inner;
use crate::manifest::fsm::rt_chain::{dir_read_inner, sift_fsm_dir_free};
use crate::manifest::mf::io::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_SCOPEDIR_MAGIC, ScratchMcxtGuard, disk_tail_blk, free_opt,
    is_tail_backed,
};
use crate::manifest::mf::rt_owners::walk_owners_inner;
use crate::manifest::mf::rt_parts::{read_parts_vec, read_scopes_inner, tier_blocks_inner};
use crate::manifest::mf::rt_read::StructReadGuard;
use crate::manifest::mf::rt_tail::part_tail_read_inner;
use crate::manifest::pg_io::{
    BUFFER_LOCK_SHARE, CSiftFsmSlabDir, SiftF2BlockEmitFn, pg_call_res, pg_check_interrupts,
    rel_nblocks, sift_f2_pg_buf_page,
};
use crate::manifest::{CSiftExtent, CSiftPartTailView};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_fsm::wire::SIFT_FSM_POOL_SPAN;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
const SIFT_BLK_META: u32 = 0;
const SIFT_BLK_DIR: u32 = 1;
const SIFT_BLK_LIST: u32 = 2;
const SIFT_BLK_PART_TAIL: u32 = 3;
const SIFT_BLK_PART: u32 = 4;
const SIFT_BLK_PACKED: u32 = 5;
const SIFT_BLK_DV: u32 = 6;
const SIFT_BLK_SLAB: u32 = 7;
const SIFT_BLK_PEND: u32 = 8;
const SIFT_BLK_DELTA: u32 = 9;
const SIFT_BLK_SCOPE_DIR: u32 = 10;
use crate::f2::manifest::common::SIFT_BLK_SCOPE;
const SIFT_BLK_JRNL: u32 = 14;
const SIFT_BLK_WIDE: u32 = 15;
const SIFT_BLK_TIER: u32 = 16;
const SIFT_BLK_FSM_LIST: u32 = 17;
use crate::f2::consts::SIFT_BLK_SLAB_FREE;
const SIFT_BLK_FREE: u32 = 19;
const SIFT_BLK_POOL: u32 = 20;
use crate::f2::consts::SIFT_BLK_STRUCT_PENDING;
use crate::f2::consts::{SIFT_L0_SLAB_SHARD_DIR, SIFT_PEND_DEL_MAGIC};
use crate::f2::manifest::common::{SIFT_FSM_BLKNO, SIFT_L0_SLAB_MAGIC};
const SIFT_PEND_DEL_SHARD_DIR: u16 = 1 << 1;
use crate::abi::consts::SIFT_COL_DELTA_MAX_PAGES;
use crate::f2::consts::SIFT_SCOPEREF_HELD;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftF2BlockWalk {
    pub rel: *mut HostRel,
    pub meta: SiftColMetaPageData,
    pub emit: SiftF2BlockEmitFn,
    pub ctx: *mut c_void,
    pub strict: bool,
    pub walk_free: bool,
    pub emit_pool: bool,
    pub keep_slabs: bool,
    pub why: *const c_char,
    pub root: [u8; BLCKSZ],
    pub slabs: CSiftFsmSlabDir,
    pub pool_lo: u32,
    pub pool_mask: u32,
    pub pool_seen: u32,
    pub packed: *mut u32,
    pub npacked: usize,
    pub max_packed: usize,
    pub cx: *mut HostMemCtx,
    pub open_cx: *mut HostMemCtx,
}
impl CSiftF2BlockWalk {
    pub(crate) fn new(
        rel: *mut HostRel,
        meta: SiftColMetaPageData,
        emit: SiftF2BlockEmitFn,
        ctx: *mut c_void,
    ) -> Self {
        Self {
            rel,
            meta,
            emit,
            ctx,
            strict: false,
            walk_free: false,
            emit_pool: false,
            keep_slabs: false,
            why: ptr::null(),
            root: [0u8; BLCKSZ],
            slabs: FromZeros::new_zeroed(),
            pool_lo: 0,
            pool_mask: 0,
            pool_seen: 0,
            packed: ptr::null_mut(),
            npacked: 0,
            max_packed: 0,
            cx: ptr::null_mut(),
            open_cx: ptr::null_mut(),
        }
    }
}
use crate::manifest::core_f2_wrap_f2r::{
    SiftF2rPgWalkOpenPartTryArgs, SiftF2rPgWalkSlabTryArgs, sift_f2r_pg_am_is_derived,
    sift_f2r_pg_emit_try, sift_f2r_pg_vacuum_delay_try, sift_f2r_pg_walk_delta_try,
    sift_f2r_pg_walk_derived_try, sift_f2r_pg_walk_dv_try, sift_f2r_pg_walk_open_part_try,
    sift_f2r_pg_walk_part_wide_try, sift_f2r_pg_walk_slab_try,
};
struct WalkRun<'a> {
    w: &'a mut CSiftF2BlockWalk,
    packed: Vec<u32>,
}
fn emit_one(
    w: &mut CSiftF2BlockWalk,
    kind: u32,
    generation: u64,
    start: u32,
    nblocks: u32,
) -> Result<(), SiftError> {
    unsafe {
        if nblocks == 0 {
            return Ok(());
        }
        if w.pool_mask != 0 {
            sift_rs_block_walk_mark_pool(
                w.pool_lo,
                SIFT_FSM_POOL_SPAN,
                start,
                nblocks,
                &mut w.pool_seen,
            );
        }
        sift_f2r_pg_emit_try(w.emit, w.ctx, kind, generation, start, nblocks)
    }
}
pub(crate) unsafe fn bw_emit_blk_inner(
    ctx: *mut c_void,
    kind: u32,
    generation: u64,
    start: u32,
    nblocks: u32,
) {
    unsafe {
        let w = &mut *ctx.cast::<CSiftF2BlockWalk>();
        if nblocks == 0 {
            return;
        }
        if w.pool_mask != 0 {
            sift_rs_block_walk_mark_pool(
                w.pool_lo,
                SIFT_FSM_POOL_SPAN,
                start,
                nblocks,
                &mut w.pool_seen,
            );
        }
        pg_call_res(w.rel, || {
            sift_f2r_pg_emit_try(w.emit, w.ctx, kind, generation, start, nblocks)
        });
    }
}
unsafe extern "C" fn on_slab_page_cb(ctx: *mut c_void, kind: u32, blk: u32) {
    unsafe { bw_emit_blk_inner(ctx, kind, 0, blk, 1) };
}
unsafe extern "C" fn on_owner_cb(arg: *mut c_void, blk: u32) {
    unsafe { bw_emit_blk_inner(arg, SIFT_BLK_DIR, 0, blk, 1) };
}
unsafe fn on_derived_emit_cb(ctx: *mut c_void, kind: u32, gen_v: u64, start: u32, n: u32) {
    unsafe {
        let run = &mut *ctx.cast::<WalkRun<'_>>();
        bw_emit_blk_inner(
            (run.w as *mut CSiftF2BlockWalk).cast(),
            kind,
            gen_v,
            start,
            n,
        );
    }
}
unsafe fn on_derived_packed_cb(ctx: *mut c_void, blk: u32) {
    let run = unsafe { &mut *ctx.cast::<WalkRun<'_>>() };
    run.packed.push(blk);
}
fn emit_extents(
    w: &mut CSiftF2BlockWalk,
    kind: u32,
    gen_v: u64,
    ext: *mut CSiftExtent,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if !ext.is_null() && n > 0 {
            for &e in sift_pg_base::guard::opt_slice(ext, n as usize) {
                emit_one(w, kind, gen_v, e.start, e.nblocks)?;
            }
        }
        free_opt(ext);
        Ok(())
    }
}
fn fail_walk(w: &mut CSiftF2BlockWalk, why: *const c_char) -> Result<bool, SiftError> {
    if w.strict {
        let msg = if why.is_null() {
            "corrupted block walk".to_owned()
        } else {
            unsafe { core::ffi::CStr::from_ptr(why) }
                .to_string_lossy()
                .into_owned()
        };
        return Err(SiftError::corrupt_index(msg));
    }
    w.why = why;
    Ok(false)
}
struct WalkChainArgs<'a0> {
    w: &'a0 mut CSiftF2BlockWalk,
    kind: u32,
    head: u32,
    ptype: u16,
    magic: u32,
    verify_sum: bool,
    link_off: u32,
    flags_off: i32,
    unsupported: u16,
}
fn walk_chain(
    WalkChainArgs {
        w,
        kind,
        head,
        ptype,
        magic,
        verify_sum,
        link_off,
        flags_off,
        unsupported,
    }: WalkChainArgs<'_>,
) -> Result<bool, SiftError> {
    let nb = rel_nblocks(w.rel)?;
    let (mut ok, mut why) = (false, ptr::null());
    let w_ptr = core::ptr::from_mut(w).cast::<c_void>();
    unsafe {
        sift_rs_bw_walk_chain(SiftRsBwWalkChainArgs {
            rel: w.rel,
            emit_ctx: w_ptr,
            kind,
            head,
            nblocks: nb,
            page_type: ptype,
            magic,
            verify_sum,
            link_off,
            flags_off,
            unsupported,
            out_ok: &mut ok,
            out_why: &mut why,
        })
    }?;
    if ok { Ok(true) } else { fail_walk(w, why) }
}
fn walk_open_part(
    run: &mut WalkRun<'_>,
    kind: u32,
    d: *const SiftPartDesc,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<(), SiftError> {
    let (mut is_packed, mut packed_blk, mut ext) = (false, INVALID_BLOCK_NUMBER, ptr::null_mut());
    let n = sift_pg_base::guard::host_out(0i32, |output, eb| unsafe {
        sift_f2r_pg_walk_open_part_try(SiftF2rPgWalkOpenPartTryArgs {
            rel: run.w.rel,
            open_cx: run.w.open_cx,
            kind,
            d,
            header_blk,
            part_gen,
            part_id,
            out_is_packed: &mut is_packed,
            out_packed_blk: &mut packed_blk,
            out_ext: &mut ext,
            out_n: output,
            err: eb,
        })
    })?;
    if is_packed {
        run.packed.push(packed_blk);
        Ok(())
    } else {
        emit_extents(run.w, kind, part_gen, ext, n)
    }
}
fn walk_delta(
    w: &mut CSiftF2BlockWalk,
    a: &SiftColDeltaAnchor,
    part_id: u32,
) -> Result<bool, SiftError> {
    if a.delta_head_blkno == INVALID_BLOCK_NUMBER {
        return Ok(true);
    }
    let (mut ext, mut n, mut bad) = (ptr::null_mut(), 0i32, false);
    unsafe { sift_f2r_pg_walk_delta_try(w.rel, a, part_id, &mut ext, &mut n, &mut bad) }?;
    if bad {
        if w.strict {
            return Err(SiftError::corrupt_index(format!(
                "The column delta chain of partition {part_id} is not what its anchor says."
            )));
        }
        return fail_walk(
            w,
            c"a column delta chain is not what its anchor says".as_ptr(),
        );
    }
    emit_extents(w, SIFT_BLK_DELTA, 0, ext, n)?;
    Ok(true)
}
fn walk_part(run: &mut WalkRun<'_>, d: &SiftPartDesc, part_id: u32) -> Result<bool, SiftError> {
    unsafe {
        if d.col_delta_blk != INVALID_BLOCK_NUMBER {
            if d.col_delta_nblocks == 0 || d.col_delta_nblocks > SIFT_COL_DELTA_MAX_PAGES {
                return fail_walk(
                    run.w,
                    c"a part has an invalid column delta page count".as_ptr(),
                );
            }
            let mut a = SiftColDeltaAnchor::none();
            a.delta_head_blkno = d.col_delta_blk;
            a.npages = d.col_delta_nblocks as u16;
            if !walk_delta(run.w, &a, part_id)? {
                return Ok(false);
            }
        }
        if d.dv_blk != INVALID_BLOCK_NUMBER {
            let (mut ext, mut n) = (ptr::null_mut(), 0i32);
            (sift_f2r_pg_walk_dv_try(run.w.rel, d, &mut ext, &mut n))?;
            emit_extents(run.w, SIFT_BLK_DV, d.part_gen, ext, n)?;
        }
        if (d.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
            let (mut wext, mut wn) = (ptr::null_mut(), 0i32);
            (sift_f2r_pg_walk_part_wide_try(
                run.w.rel,
                run.w.open_cx,
                d,
                part_id,
                &mut wext,
                &mut wn,
            ))?;
            emit_extents(run.w, SIFT_BLK_WIDE, 0, wext, wn)?;
            walk_open_part(
                run,
                SIFT_BLK_PART,
                d,
                INVALID_BLOCK_NUMBER,
                d.part_gen,
                part_id,
            )?;
        }
        Ok(true)
    }
}
fn walk_slab(
    w: &mut CSiftF2BlockWalk,
    e: &SiftPartitionEntry,
    l0_head: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if l0_head == INVALID_BLOCK_NUMBER {
            return Ok(true);
        }
        if l0_head >= rel_nblocks(w.rel)? {
            return fail_walk(
                w,
                c"a page reference lies past the end of the file".as_ptr(),
            );
        }
        let w_ptr = core::ptr::from_mut(w).cast::<c_void>();
        let (is_dir, bad, wext, wn) = sift_pg_base::guard::host_out(
            (false, false, ptr::null_mut(), 0i32),
            |(is_dir, bad, wext, wn), eb| {
                sift_f2r_pg_walk_slab_try(SiftF2rPgWalkSlabTryArgs {
                    rel: w.rel,
                    open_cx: w.open_cx,
                    part_id: e.part_id,
                    l0_head,
                    emit_ctx: w_ptr,
                    on_slab_page: on_slab_page_cb,
                    out_is_dir: is_dir,
                    out_bad: bad,
                    out_wide: wext,
                    out_nwide: wn,
                    err: eb,
                })
            },
        )?;
        if bad {
            free_opt(wext);
            return fail_walk(w, c"a page is not what its reference says".as_ptr());
        }
        if !is_dir
            && !walk_chain(WalkChainArgs {
                w,
                kind: SIFT_BLK_SLAB,
                head: l0_head,
                ptype: SiftPageType::L0Slab as u16,
                magic: SIFT_L0_SLAB_MAGIC,
                verify_sum: false,
                link_off: 12,
                flags_off: 4,
                unsupported: SIFT_L0_SLAB_SHARD_DIR,
            })?
        {
            free_opt(wext);
            return Ok(false);
        }
        emit_extents(w, SIFT_BLK_WIDE, 0, wext, wn)?;
        Ok(true)
    }
}
fn walk_partition(run: &mut WalkRun<'_>, e: &SiftPartitionEntry) -> Result<bool, SiftError> {
    unsafe {
        let nb = rel_nblocks(run.w.rel)?;
        let (mut ok, mut why) = (false, ptr::null());
        let w_ptr = (run.w as *mut CSiftF2BlockWalk).cast::<c_void>();
        (sift_rs_bw_walk_partlist(SiftRsBwWalkPartlistArgs {
            rel: run.w.rel,
            emit_ctx: w_ptr,
            list_kind: SIFT_BLK_LIST,
            manifest_blk: e.manifest_blk,
            part_id: e.part_id,
            entry_nparts: e.nparts,
            nblocks: nb,
            out_ok: &mut ok,
            out_why: &mut why,
        }))?;
        if !ok {
            return fail_walk(run.w, why);
        }
        let parts = read_parts_vec(run.w.rel, e, None, None, None, None)?.unwrap_or_default();
        for p in &parts {
            pg_check_interrupts()?;
            if !walk_part(run, p, e.part_id as u32)? {
                return Ok(false);
            }
        }
        let mut tv = CSiftPartTailView::none(false);
        if is_tail_backed(e) && disk_tail_blk(e) != INVALID_BLOCK_NUMBER {
            let tblk = disk_tail_blk(e);
            let (mut tok, mut twhy) = (false, ptr::null());
            (sift_rs_bw_read_tail(
                run.w.rel,
                tblk,
                e.part_id as u32,
                nb,
                &mut tv,
                &mut tok,
                &mut twhy,
            ))?;
            if !tok {
                return fail_walk(run.w, twhy);
            }
            emit_one(run.w, SIFT_BLK_PART_TAIL, 0, tblk, 1)?;
        } else {
            part_tail_read_inner(run.w.rel, e, &mut tv)?;
        }
        if !walk_delta(run.w, &tv.col_delta, e.part_id as u32)? {
            return Ok(false);
        }
        if !walk_slab(run.w, e, tv.l0_head)? {
            return Ok(false);
        }
        walk_chain(WalkChainArgs {
            w: run.w,
            kind: SIFT_BLK_PEND,
            head: tv.pd_head,
            ptype: SiftPageType::PendDel as u16,
            magic: SIFT_PEND_DEL_MAGIC,
            verify_sum: false,
            link_off: 12,
            flags_off: 4,
            unsupported: SIFT_PEND_DEL_SHARD_DIR,
        })
    }
}
fn walk_allocator(w: &mut CSiftF2BlockWalk) -> Result<(), SiftError> {
    unsafe {
        let buf = read_root_inner(w.rel, BUFFER_LOCK_SHARE)?;
        ptr::copy_nonoverlapping(buf.page, w.root.as_mut_ptr(), BLCKSZ);
        if w.keep_slabs {
            let root_copy: *mut u8 = try_alloc(sift_r3_current_mcxt(), BLCKSZ, false, false)?;
            ptr::copy_nonoverlapping(w.root.as_ptr(), root_copy, BLCKSZ);
            w.slabs = dir_read_inner(w.rel, root_copy, ptr::null_mut())?;
            *w.slabs.own = true;
        }
        let nb = rel_nblocks(w.rel)?;
        let w_ptr = core::ptr::from_mut(w).cast::<c_void>();
        sift_rs_bw_walk_allocator(SiftRsBwWalkAllocatorArgs {
            rel: w.rel,
            emit_ctx: w_ptr,
            root_page: w.root.as_ptr(),
            nblocks: nb,
            walk_free: w.walk_free,
            kind_struct: SIFT_BLK_STRUCT_PENDING,
            kind_list: SIFT_BLK_FSM_LIST,
            kind_free: SIFT_BLK_FREE,
            kind_slab_free: SIFT_BLK_SLAB_FREE,
            out_pool_lo: &mut w.pool_lo,
            out_pool_mask: &mut w.pool_mask,
        })
    }
}
fn walk_owners(run: &mut WalkRun<'_>) -> Result<bool, SiftError> {
    unsafe {
        let guard = StructReadGuard::lock(run.w.rel)?;
        let page = sift_f2_pg_buf_page(guard.as_ref().meta);
        run.w.meta = (*page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>())
        .clone();
        walk_allocator(run.w)?;
        let (tier, ntier) = tier_blocks_inner(run.w.rel, &run.w.meta)?;
        if (run.w.meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
            walk_owners_inner(
                run.w.rel,
                on_owner_cb as *const c_void,
                (run.w as *mut CSiftF2BlockWalk).cast(),
            )?;
        }
        if !tier.is_null() {
            for i in 0..ntier as usize {
                emit_one(run.w, SIFT_BLK_TIER, 0, *tier.add(i), 1)?;
            }
            free_opt(tier);
        }
        let (mut entries, mut nentries, mut dir_ok, mut why) =
            (ptr::null_mut(), 0i32, false, ptr::null());
        let nb = rel_nblocks(run.w.rel)?;
        let (rel, root_blk, root_lvl) = (
            run.w.rel,
            run.w.meta.partdir_root_blk,
            run.w.meta.partdir_level,
        );
        let w_ptr = (run.w as *mut CSiftF2BlockWalk).cast::<c_void>();
        sift_rs_bw_walk_partdir(SiftRsBwWalkPartdirArgs {
            rel,
            emit_ctx: w_ptr,
            dir_kind: SIFT_BLK_DIR,
            root_blk,
            root_level: root_lvl,
            nblocks: nb,
            out_entries: &mut entries,
            out_n: &mut nentries,
            out_ok: &mut dir_ok,
            out_why: &mut why,
        })?;
        struct EntriesGuard(*mut SiftPartitionEntry, i32);
        impl Drop for EntriesGuard {
            fn drop(&mut self) {
                unsafe { sift_rs_bw_free_entries(self.0, self.1) };
            }
        }
        let _eg = EntriesGuard(entries, nentries);
        let mut ok = if dir_ok { true } else { fail_walk(run.w, why)? };
        for i in 0..nentries as usize {
            if !ok {
                break;
            }
            let ent = *entries.add(i);
            ok = walk_partition(run, &ent)?;
        }
        if ok {
            if sift_f2r_pg_am_is_derived(run.w.meta.common.am_kind) {
                let run_ptr = (run as *mut WalkRun<'_>).cast::<c_void>();
                host_result!(sift_f2r_pg_walk_derived_try(
                    run.w.rel,
                    &run.w.meta,
                    run.w.open_cx,
                    run_ptr,
                    on_derived_emit_cb,
                    on_derived_packed_cb
                ))?;
            } else {
                let (mut refs, mut nrefs) = (ptr::null_mut(), 0i32);
                read_scopes_inner(run.w.rel, &run.w.meta, &mut refs, &mut nrefs)?;
                let sblk = run.w.meta.scope_dir_blk;
                if sblk != INVALID_BLOCK_NUMBER
                    && !walk_chain(WalkChainArgs {
                        w: run.w,
                        kind: SIFT_BLK_SCOPE_DIR,
                        head: sblk,
                        ptype: SiftPageType::ScopeDir as u16,
                        magic: SIFT_SCOPEDIR_MAGIC,
                        verify_sum: true,
                        link_off: 12,
                        flags_off: -1,
                        unsupported: 0,
                    })?
                {
                    free_opt(refs);
                    return Ok(false);
                }
                if !refs.is_null() {
                    for i in 0..nrefs as usize {
                        let r: SiftManifestScopeRef = *refs.add(i);
                        if (r.flags & SIFT_SCOPEREF_HELD) != 0
                            && r.header_blk != INVALID_BLOCK_NUMBER
                        {
                            walk_open_part(
                                run,
                                SIFT_BLK_SCOPE,
                                ptr::null(),
                                r.header_blk,
                                r.meta_gen,
                                0,
                            )?;
                        }
                    }
                    free_opt(refs);
                }
                let (mut jok, mut jwhy) = (false, ptr::null());
                let nb2 = rel_nblocks(run.w.rel)?;
                let w_ptr2 = (run.w as *mut CSiftF2BlockWalk).cast::<c_void>();
                sift_rs_bw_walk_journal(
                    run.w.rel,
                    w_ptr2,
                    SIFT_BLK_JRNL,
                    run.w.meta.jrnl_blk,
                    nb2,
                    &mut jok,
                    &mut jwhy,
                )?;
                ok = if jok { true } else { fail_walk(run.w, jwhy)? };
            }
        }
        Ok(ok)
    }
}
pub(crate) fn walk_blocks_inner(walk: &mut CSiftF2BlockWalk) -> Result<bool, SiftError> {
    unsafe {
        walk.cx = sift_r3_current_mcxt();
        let open_guard = ScratchMcxtGuard::aside(c"sift f2 block walk part")?;
        walk.open_cx = open_guard.cx;
        walk.why = ptr::null();
        walk.pool_seen = 0;
        walk.npacked = 0;
        walk.max_packed = 0;
        walk.packed = ptr::null_mut();
        walk.slabs = CSiftFsmSlabDir::default();
        emit_one(walk, SIFT_BLK_META, 0, 0, SIFT_FSM_BLKNO + 1)?;
        sift_f2r_pg_vacuum_delay_try()?;
        let mut run = WalkRun {
            w: walk,
            packed: Vec::new(),
        };
        let ok = walk_owners(&mut run)?;
        if ok {
            if !run.packed.is_empty() {
                let n = sift_rs_block_walk_dedup(run.packed.as_mut_ptr(), run.packed.len());
                for &blk in &run.packed[..n] {
                    emit_one(run.w, SIFT_BLK_PACKED, 0, blk, 1)?;
                }
            }
            if run.w.emit_pool && run.w.pool_mask != 0 {
                let mut blks = [0u32; SIFT_FSM_POOL_SPAN as usize];
                let mut n = 0u32;
                (sift_rs_block_walk_lost_pool(SiftRsBlockWalkLostPoolArgs {
                    pool_lo: run.w.pool_lo,
                    pool_mask: run.w.pool_mask,
                    pool_seen: run.w.pool_seen,
                    pool_span: SIFT_FSM_POOL_SPAN,
                    high_water: run.w.meta.high_water,
                    out: blks.as_mut_ptr(),
                    out_cap: blks.len() as u32,
                    out_n: &mut n,
                }))?;
                for &blk in &blks[..n as usize] {
                    sift_f2r_pg_emit_try(run.w.emit, run.w.ctx, SIFT_BLK_POOL, 0, blk, 1)?;
                }
            }
        }
        if !run.w.slabs.blk.is_null() && (!run.w.keep_slabs || !ok) {
            sift_fsm_dir_free(&mut run.w.slabs);
            run.w.slabs = CSiftFsmSlabDir::default();
        }
        run.w.open_cx = ptr::null_mut();
        Ok(ok)
    }
}
