use crate::c::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::{new_gen_inner, part_tail_commit_heads_inner};
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::build::bl::{BuildRuntime, StageRows, bl_dsm_fail};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::common::{err_from_buf, scope_alloc};
use crate::f2::storage::l0::ops::hot::lock_range_impl;
use crate::f2::storage::l0::ops::href::{
    SIFT_L0_APPENDED, SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_HEAPREF_HARD_ROWS,
    SIFT_L0_HEAPREF_MAX_PAGES, SIFT_L0_MICRO_MIN, SIFT_L0_MOVED, SIFT_L0_NO_ROOM,
    SIFT_L0_SLAB_FLUSH_ROWS, sift_l0_href_add, sift_l0_href_format, sift_l0_href_seal,
    sift_r3_l0_href_chain_append, sift_r3_l0_href_first,
};
use crate::f2::storage::l0::ops::shard_dir::sift_l0_page_is_dir;
use crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_stamp;
use crate::f2::storage::l0::ops::{
    CL0Bounds, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_SEALED, SIFT_PT_L0_SLAB, sift_l0_bounds_contains,
};
use crate::f2::storage::l0::uniq::{CChainStamp, CL0HeapRef, SIFT_L0_HEAPREF_CAP};
use crate::f2::storage::part::base::format_abi::sift_r3_pf_page_init_part;
use crate::f2::storage::root::stor::{stor_globals, stor_rel_info};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_host::SiftError;
use sift_pg_base::host_result;
#[inline]
unsafe fn sift_l0_href_room(pg: *const c_char) -> u32 {
    let page_rows = u32::from(unsafe { *pg.byte_add(24 + 16).cast::<u16>() });
    (SIFT_L0_HEAPREF_CAP as u32).saturating_sub(page_rows)
}
use crate::f2::storage::abi::consts::{
    SIFT_L0_FRESH_MAX, SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_INDEX, SIFT_PEND_DEL_WAIT_SLAB,
    SIFT_PEND_DEL_WAITING,
};
use crate::storage::l0::ops::pg::href_io::{
    CHrefIo, CMetaNew, bl_unlock_rel_buf, sift_r3_l0h_href_io_init, sift_r3_l0h_io_rec_begin_try,
    sift_r3_l0h_io_rec_done_try, sift_r3_l0h_request_flush_try,
};
pub unsafe fn sift_r3_l0h_spare_fill_try(h_raw: *mut CHrefIo) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let mut ieb = SiftErrBuf::default();
            if { sift_host_check_interrupts(&mut ieb) } != SiftStatus::Ok {
                return Err(err_from_buf(SiftStatus::ErrCanceled, &ieb));
            }
            let h = { &mut *h_raw };
            let gen0 = if h.nbare > 0 {
                new_gen_inner(h.rel, h.nbare as u32)?
            } else {
                0
            };
            while h.nbare > 0 {
                h.nbare -= 1;
                let i = h.nbare as usize;
                let page = CMetaNew {
                    blk: h.bare[i],
                    _pad: 0,
                    gen_id: gen0 + (i as u64),
                };
                if (h.nspare as usize) < SIFT_L0_FRESH_MAX {
                    h.spare[h.nspare as usize] = page;
                    h.nspare += 1;
                } else {
                    {
                        crate::f2::storage::l0::del::pg::meta_new_release_inner(h.rel, page.blk)?;
                    }
                }
            }
            while (h.nspare as usize) < SIFT_L0_FRESH_MAX {
                let m =
                    { crate::f2::storage::l0::del::pg::meta_new_inner(h.rel, ptr::null_mut())? };
                h.spare[h.nspare as usize] = CMetaNew {
                    blk: m.blk,
                    _pad: 0,
                    gen_id: m.gen_id,
                };
                h.nspare += 1;
            }
            let mut blks = [0u32; SIFT_L0_FRESH_MAX];
            for i in 0..h.nspare as usize {
                blks[i] = h.spare[i].blk;
            }
            let mut cr = StageRows {
                rows: blks.as_mut_ptr().cast(),
                ..StageRows::new(0, 6, h.rel.cast())
            };
            cr.result_code = h.nspare;
            {
                cr.flush_result()?
            };
            Ok(())
        })()
    }
}
pub unsafe fn sift_r3_l0h_spare_release_try(h_raw: *mut CHrefIo) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let h = { &mut *h_raw };
            let mut blks = [0u32; SIFT_L0_FRESH_MAX];
            for i in 0..h.nspare as usize {
                blks[i] = h.spare[i].blk;
            }
            let mut r = StageRows {
                rows: blks.as_mut_ptr().cast(),
                ..StageRows::new(0, 8, h.rel.cast())
            };
            r.page = (&raw mut h.nspare).cast();
            {
                r.flush_result()?
            };
            r.rows = h.bare.as_mut_ptr().cast();
            r.page = (&raw mut h.nbare).cast();
            {
                r.flush_result()?
            };
            for i in 0..h.nfresh as usize {
                blks[i] = h.fresh[i].blk;
            }
            r.rows = blks.as_mut_ptr().cast();
            r.page = (&raw mut h.nfresh).cast();
            {
                r.flush_result()?
            };
            Ok(())
        })()
    }
}
pub unsafe fn sift_r3_l0h_spare_abort(h_raw: *mut CHrefIo, holdoff: u32) {
    unsafe {
        let h = { &mut *h_raw };
        let mut cr = BuildRuntime::default();
        cr.kind = 2;
        cr.mode = 7;
        cr.state = (&raw mut h.x).cast();
        cr.oid = holdoff;
        cr.result_code = h.rd;
        {
            cr.inspect()
        };
        h.rd = 0;
        let mut blks = [0u32; SIFT_L0_FRESH_MAX];
        for i in 0..h.nspare as usize {
            blks[i] = h.spare[i].blk;
        }
        let mut r1 = BuildRuntime {
            kind: 2,
            mode: 15,
            state: h.rel.cast(),
            relation: (blks.as_mut_ptr()).cast(),
            page: (&raw mut h.nspare).cast(),
            ..Default::default()
        };
        {
            r1.inspect()
        };
        r1.relation = h.bare.as_mut_ptr().cast();
        r1.page = (&raw mut h.nbare).cast();
        {
            r1.inspect()
        };
        for i in 0..h.nfresh as usize {
            blks[i] = h.fresh[i].blk;
        }
        r1.relation = blks.as_mut_ptr().cast();
        r1.page = (&raw mut h.nfresh).cast();
        {
            r1.inspect()
        };
    }
}
fn href_eff_limits() -> (u32, u32, u32) {
    let lim = unsafe {
        sift_host_limit_get(
            c"l0_slab_flush_rows".as_ptr(),
            i64::from(SIFT_L0_SLAB_FLUSH_ROWS),
        )
    } as u32;
    if lim < SIFT_L0_SLAB_FLUSH_ROWS {
        (lim, lim, SIFT_L0_HEAPREF_MAX_PAGES)
    } else {
        (lim, SIFT_L0_HEAPREF_HARD_ROWS, SIFT_L0_HEAPREF_HARD_PAGES)
    }
}
unsafe fn href_page_takes(
    rel: *mut HostRel,
    part_id: u64,
    tail: u32,
    pg: *const c_char,
    n: u32,
    in_place: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if sift_l0_page_is_dir(pg) {
            return Ok(false);
        }
        {
            host_result!(
                crate::f2::storage::part::base::format_abi::sift_r3_pf_page_expect_try(
                    rel,
                    pg,
                    tail,
                    SIFT_PT_L0_SLAB,
                    0,
                    part_id as u32
                )
            )
        }?;
        let (soft_rows, hard_rows, hard_pages) = href_eff_limits();
        let oltp = n < SIFT_L0_MICRO_MIN as u32;
        let row_lim = if oltp { hard_rows } else { soft_rows };
        let page_lim = if oltp {
            hard_pages
        } else {
            SIFT_L0_HEAPREF_MAX_PAGES
        };
        let sl = pg.cast::<u8>().add(24).cast::<L0SlabPageHeader>();
        let flags = (*sl).flags;
        let chain_pages = u32::from((*sl).chain_pages);
        let chain_rows = (*sl).chain_rows;
        if (flags & SIFT_L0_SLAB_HEAPREF) == 0 {
            return Ok(false);
        }
        if (flags & SIFT_L0_SLAB_SEALED) != 0 && (in_place || !(oltp && hard_rows > soft_rows)) {
            return Ok(false);
        }
        if !(chain_rows < row_lim
            && chain_pages < page_lim
            && chain_rows + n <= page_lim * (SIFT_L0_HEAPREF_CAP as u32))
        {
            return Ok(false);
        }
        Ok(!in_place || sift_l0_href_room(pg) >= n)
    }
}
pub unsafe fn sift_r3_l0h_seal_if_full_try(
    rel: *mut HostRel,
    part_id: u64,
    tail: u32,
    watchdog_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let (soft_rows, hard_rows, hard_pages) = href_eff_limits();
            let mut br = StageRows {
                result_code: 1,
                count: 1,
                oid: tail,
                block: part_id as u32,
                part_id: u32::from(SIFT_PT_L0_SLAB),
                ..StageRows::new(1, 2, rel.cast())
            };
            {
                br.flush_result()?
            };
            let sl = { br.rows.cast::<u8>().add(24) };
            let flags = { *sl.add(4).cast::<u16>() };
            let cp = u32::from({ *sl.add(18).cast::<u16>() });
            let cr = { *sl.add(20).cast::<u32>() };
            {
                bl_unlock_rel_buf(br.detail)
            };
            let full = cr >= hard_rows || cp >= hard_pages;
            let mut watchdog = full
                || cr >= soft_rows / 2
                || cp >= SIFT_L0_HEAPREF_MAX_PAGES / 2
                || (flags & SIFT_L0_SLAB_SEALED) != 0;
            if full {
                br.result_code = 2;
                {
                    br.flush_result()?
                };
                let sl2 = { br.rows.cast::<u8>().add(24) };
                let cp2 = u32::from({ *sl2.add(18).cast::<u16>() });
                let cr2 = { *sl2.add(20).cast::<u32>() };
                if cr2 >= hard_rows || cp2 >= hard_pages {
                    let mut x = [0u8; 80];
                    let mut xr = StageRows {
                        rows: (x.as_mut_ptr()).cast(),
                        ..StageRows::new(1, 3, rel.cast())
                    };
                    {
                        xr.flush_result()?
                    };
                    xr.result_code = 1;
                    xr.count = br.detail;
                    xr.detail = 0;
                    {
                        xr.flush_result()?
                    };
                    {
                        sift_l0_href_seal(xr.page.cast())
                    };
                    xr.result_code = 2;
                    {
                        xr.flush_result()?
                    };
                    watchdog = true;
                } else {
                    {
                        bl_unlock_rel_buf(br.detail)
                    };
                }
            }
            {
                *watchdog_out = watchdog
            };
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_l0h_note_cold_href_flush() {
    let mut r = BuildRuntime {
        kind: 1,
        mode: 4,
        ..Default::default()
    };
    unsafe { r.inspect() };
}
#[derive(Debug)]
pub struct SiftR3L0hAppendChainTryArgs {
    pub rel: *mut HostRel,
    pub entry_raw: *const sift_f2_manifest::SiftPartitionEntry,
    pub tv_raw: *mut CSiftPartTailView,
    pub key_lo: *const u8,
    pub head: u32,
    pub refs: *const CL0HeapRef,
    pub n: u32,
    pub bounds: *const CL0Bounds,
    pub tail_out: *mut u32,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_l0h_append_chain_try(
    SiftR3L0hAppendChainTryArgs {
        rel,
        entry_raw,
        tv_raw,
        key_lo,
        head,
        refs,
        n,
        bounds,
        tail_out,
        err,
    }: SiftR3L0hAppendChainTryArgs,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let entry = { &*entry_raw };
            let tv = { &mut *tv_raw };
            if head != INVALID_BLOCK_NUMBER && !bounds.is_null() {
                {
                    crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_part_tail_widen_bounds_try(
                        rel,
                        entry_raw.cast(),
                        tv_raw.cast(),
                        bounds,
                    )
                }?;
            }
            let mut h = CHrefIo::zeroed();
            {
                sift_r3_l0h_href_io_init((&raw mut h).cast(), rel, entry.part_id as u32)
            };
            let mut loc = CRelFileLocator::default();
            {
                stor_rel_info(rel, (&raw mut loc).cast())
            };
            let run = (|| -> Result<u32, SiftError> {
                let tail = if head == INVALID_BLOCK_NUMBER {
                    let k = n.min(SIFT_L0_HEAPREF_CAP as u32);
                    { host_result!(sift_r3_l0h_io_rec_begin_try(&h.io)) }?;
                    let mut first_b: u32 = INVALID_BLOCK_NUMBER;
                    { sift_r3_l0_href_first(&h.io, refs, k, &mut first_b) }?;
                    { host_result!(sift_r3_l0h_io_rec_done_try(&h.io)) }?;
                    if k < n {
                        let mut tb: u32 = INVALID_BLOCK_NUMBER;
                        {
                            sift_r3_l0_href_chain_append(
                                &h.io,
                                first_b,
                                refs.add(k as usize),
                                n - k,
                                &mut tb,
                            )
                        }?;
                        tb
                    } else {
                        first_b
                    }
                } else {
                    let mut tb: u32 = INVALID_BLOCK_NUMBER;
                    { sift_r3_l0_href_chain_append(&h.io, head, refs, n, &mut tb) }?;
                    tb
                };
                if tail != head {
                    let mut cs_pages: u32 = 0;
                    let mut cs_count: u64 = 0;
                    if tail != INVALID_BLOCK_NUMBER {
                        let mut stamp = { core::mem::zeroed::<CChainStamp>() };
                        { sift_r3_l0_slab_stamp(rel, entry.part_id, tail, (&raw mut stamp)) }?;
                        cs_pages = stamp.pages;
                        cs_count = stamp.count;
                    }
                    let mut edit = { core::mem::zeroed::<CSiftManifestEdit>() };
                    edit.part_id = entry.part_id;
                    edit.key_lo = key_lo;
                    edit.set_l0_slab = true;
                    edit.new_l0_slab_blk = tail;
                    edit.new_l0_pages = cs_pages;
                    edit.new_l0_rows = cs_count;
                    {
                        edit_set_l0_bounds(
                            &mut edit,
                            head != INVALID_BLOCK_NUMBER,
                            Some(tv),
                            bounds,
                        )
                    };
                    {
                        part_tail_commit_heads_inner(rel, entry, tv, &edit)?
                    };
                }
                Ok(tail)
            })();
            match run {
                Ok(t) => {
                    {
                        *tail_out = t
                    };
                    Ok(())
                }
                Err(e) => {
                    {
                        sift_fsm_note_orphans((&raw const loc))
                    };
                    Err(e)
                }
            }
        })();
        unit_to_status(res, err)
    }
}
pub(crate) unsafe fn edit_set_l0_bounds(
    edit: &mut CSiftManifestEdit,
    widen_existing: bool,
    tv: Option<&CSiftPartTailView>,
    bounds: *const CL0Bounds,
) {
    unsafe {
        if bounds.is_null() {
            return;
        }
        edit.set_l0_bounds = true;
        if let Some(tv) = tv {
            let nb = {
                crate::f2::manifest::aux::sift_l0_bounds_widen(
                    widen_existing,
                    (&raw const tv.l0_bounds),
                    bounds.cast(),
                )
            };
            {
                ptr::copy_nonoverlapping(
                    (&raw const nb).cast::<u8>(),
                    (&raw mut edit.new_l0_bounds).cast::<u8>(),
                    size_of::<CL0Bounds>(),
                );
            }
        } else {
            {
                ptr::copy_nonoverlapping(
                    bounds.cast::<u8>(),
                    (&raw mut edit.new_l0_bounds).cast::<u8>(),
                    size_of::<CL0Bounds>(),
                );
            }
        }
    }
}
pub(crate) unsafe fn slab_pdel_can_place(
    rel: *mut HostRel,
    e: &sift_f2_manifest::SiftPartitionEntry,
    tv: &CSiftPartTailView,
    dels: *const c_void,
    ndel: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        crate::f2::storage::l0::del::pg::pend_del_can_place_inner(
            rel,
            ptr::from_ref(e).cast(),
            ptr::from_ref(tv).cast(),
            dels.cast(),
            ndel,
        )
    }
}
pub(crate) unsafe fn slab_widen_bounds_if_head(
    rel: *mut HostRel,
    e: &sift_f2_manifest::SiftPartitionEntry,
    tv: &CSiftPartTailView,
    bounds: *const CL0Bounds,
) -> Result<(), SiftError> {
    if tv.l0_head != INVALID_BLOCK_NUMBER && !bounds.is_null() {
        unsafe {
            crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_part_tail_widen_bounds_try(
                rel,
                ptr::from_ref(e).cast(),
                ptr::from_ref(tv).cast(),
                bounds,
            )
        }?;
    }
    Ok(())
}
pub(crate) unsafe fn init_slab_edit(
    part_id: u64,
    key_lo: *const u8,
    published: &mut bool,
) -> CSiftManifestEdit {
    let mut edit = unsafe { core::mem::zeroed::<CSiftManifestEdit>() };
    edit.part_id = part_id;
    edit.key_lo = key_lo;
    edit.committed = published;
    edit
}
pub(crate) unsafe fn slab_alloc_and_begin(
    rel: *mut HostRel,
    guard: *mut u8,
    tv: &CSiftPartTailView,
    fail_tag: &core::ffi::CStr,
    x: *mut u8,
) -> Result<(CMetaNew, CMetaNew), SiftError> {
    let mut sp = CMetaNew {
        blk: INVALID_BLOCK_NUMBER,
        _pad: 0,
        gen_id: 0,
    };
    let mut pp = CMetaNew {
        blk: INVALID_BLOCK_NUMBER,
        _pad: 0,
        gen_id: 0,
    };
    unsafe { alloc_head_pages(rel, guard, tv, &mut sp, &mut pp, fail_tag, x)? };
    Ok((sp, pp))
}
pub(crate) unsafe fn slab_guard_setup(
    rel: *mut HostRel,
) -> Result<(*mut u8, *mut u8, u32), SiftError> {
    let guard = scope_alloc(1400, false)?.cast::<u8>();
    let x = scope_alloc(80, true)?.cast::<u8>();
    unsafe { crate::f2::storage::build::bl::bl_guard_cmd(guard, rel, 0, false) };
    let ho = { stor_globals().part_id };
    Ok((guard, x, ho))
}
pub(crate) unsafe fn slab_guard_teardown(
    guard: *mut u8,
    x: *mut u8,
    ho: u32,
    published: bool,
    committed: *mut bool,
    failed: bool,
) {
    unsafe {
        if failed {
            let mut cr = BuildRuntime {
                kind: 2,
                mode: 7,
                state: x.cast(),
                ..Default::default()
            };
            cr.oid = ho;
            cr.result_code = 0;
            {
                cr.inspect()
            };
        } else {
            let mut ar = BuildRuntime {
                kind: 2,
                mode: 8,
                state: x.cast(),
                ..Default::default()
            };
            {
                ar.inspect()
            };
        }
        if published && !committed.is_null() {
            {
                *committed = true
            };
        }
        {
            crate::f2::storage::build::bl::bl_guard_cmd(guard, ptr::null_mut(), 2, published);
            sift_host_free(x);
            sift_host_free(guard);
        }
    }
}
pub(crate) unsafe fn slab_pdel_place(
    rel: *mut HostRel,
    e: &sift_f2_manifest::SiftPartitionEntry,
    tv: &CSiftPartTailView,
    dels: *const c_void,
    ndel: c_int,
    pb: c_int,
    x: *mut u8,
) -> Result<*mut c_char, SiftError> {
    unsafe {
        crate::f2::storage::l0::del::pg::pend_del_place_inner(
            x.cast(),
            rel,
            ptr::from_ref(e).cast(),
            ptr::from_ref(tv).cast(),
            pb,
            dels.cast(),
            ndel,
        )
        .map(|p| p.cast())
    }
}
pub(crate) unsafe fn slab_pdel_first(
    rel: *mut HostRel,
    x: *mut u8,
    pp: CMetaNew,
    part_id: u64,
    dels: *const c_void,
    ndel: c_int,
) -> Result<u32, SiftError> {
    let page = crate::f2::storage::l0::del::CMetaNew {
        blk: pp.blk,
        _pad: 0,
        gen_id: pp.gen_id,
    };
    unsafe {
        crate::f2::storage::l0::del::pg::pend_del_first_inner(
            x.cast(),
            rel,
            page,
            part_id,
            dels.cast(),
            ndel,
        )
    }
}
unsafe fn pin_blk(rel: *mut HostRel, blk: u32, mode: i32) -> Result<i32, SiftError> {
    Ok(unsafe { crate::f2::storage::build::bl::bl_blk_open(rel, blk, mode, false, 0, 0)? }.0)
}
unsafe fn new_meta(rel: *mut HostRel, guard: *mut u8) -> Result<CMetaNew, SiftError> {
    let m = unsafe { crate::f2::storage::l0::del::pg::meta_new_inner(rel, guard.cast())? };
    Ok(CMetaNew {
        blk: m.blk,
        _pad: 0,
        gen_id: m.gen_id,
    })
}
pub(crate) unsafe fn alloc_head_pages(
    rel: *mut HostRel,
    guard: *mut u8,
    tv: &CSiftPartTailView,
    slab_page: &mut CMetaNew,
    pend_page: &mut CMetaNew,
    fail_tag: &core::ffi::CStr,
    x: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        if tv.l0_head == INVALID_BLOCK_NUMBER {
            *slab_page = new_meta(rel, guard)?;
        }
        if tv.pd_head == INVALID_BLOCK_NUMBER {
            *pend_page = new_meta(rel, guard)?;
        }
        if bl_dsm_fail(fail_tag) {
            return Err(SiftError::limit(
                format!(
                    "sift test: the pages of a new slab were taken and its append failed ({})",
                    fail_tag.to_string_lossy()
                ),
                "Reset sift.test_dsm_fail.",
            ));
        }
        let mut xr = StageRows {
            rows: x.cast(),
            ..StageRows::new(1, 3, rel.cast())
        };
        xr.flush_result()
    }
}
pub(crate) unsafe fn part_change_unlock_l0(rel: *mut HostRel, part_id: u64) {
    let mut r = BuildRuntime::default();
    r.kind = 2;
    r.mode = 10;
    r.state = rel.cast();
    r.value = part_id;
    r.result_code = 0;
    unsafe { r.inspect() };
}
#[derive(Debug)]
pub struct SiftR3L0hAppendDeletingTryArgs {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub refs: *const CL0HeapRef,
    pub n: u32,
    pub bounds: *const CL0Bounds,
    pub dels: *const c_void,
    pub ndel: c_int,
    pub out: *mut c_int,
}
pub unsafe fn sift_r3_l0h_append_deleting_try(
    SiftR3L0hAppendDeletingTryArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        refs,
        n,
        bounds,
        dels,
        ndel,
        out,
    }: SiftR3L0hAppendDeletingTryArgs,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let mut e = sift_f2_manifest::SiftPartitionEntry::default();
            if !lock_range_impl(rel, part_id, key_lo, key_hi, (&raw mut e).cast())? {
                {
                    *out = SIFT_L0_MOVED
                };
                return Ok(());
            }
            let mut tv = { core::mem::zeroed::<CSiftPartTailView>() };
            part_tail_read_inner(rel, &e, &mut tv)?;
            let ho = { stor_globals().part_id };
            let mut tbr = BuildRuntime {
                kind: 2,
                mode: 14,
                state: ((&raw const e).cast_mut()).cast(),
                ..Default::default()
            };
            {
                tbr.inspect()
            };
            let would_widen = tbr.result_code != 0
                && tv.l0_head != INVALID_BLOCK_NUMBER
                && !bounds.is_null()
                && !{ sift_l0_bounds_contains((&raw const tv.l0_bounds), bounds.cast()) };
            let mut pd_buf: c_int = 0;
            let mut l0_buf: c_int = 0;
            if tv.l0_head != INVALID_BLOCK_NUMBER
                && tv.pd_head != INVALID_BLOCK_NUMBER
                && !would_widen
            {
                let mut legacy_fwd = false;
                pd_buf = {
                    crate::f2::storage::l0::del::pg::pend_del_try_lock_inner(
                        rel,
                        (&raw const e).cast(),
                        (&raw const tv).cast(),
                        dels.cast(),
                        ndel,
                        &mut legacy_fwd,
                    )?
                };
                if pd_buf != 0 {
                    let mut br = StageRows {
                        result_code: 2,
                        oid: tv.l0_head,
                        ..StageRows::new(1, 2, rel.cast())
                    };
                    {
                        br.flush_result()?
                    };
                    let lb = br.detail;
                    if !{ href_page_takes(rel, part_id, tv.l0_head, br.rows.cast(), n, true)? } {
                        {
                            bl_unlock_rel_buf(lb);
                            bl_unlock_rel_buf(pd_buf);
                            part_change_unlock_l0(rel, part_id);
                            *out = SIFT_L0_NO_ROOM;
                        }
                        return Ok(());
                    }
                    l0_buf = lb;
                } else if !legacy_fwd {
                    {
                        part_change_unlock_l0(rel, part_id);
                        *out = SIFT_L0_NO_ROOM;
                    }
                    return Ok(());
                }
            }
            if pd_buf == 0 {
                let mut room = if tv.l0_head == INVALID_BLOCK_NUMBER {
                    n <= SIFT_L0_HEAPREF_CAP as u32
                } else {
                    false
                };
                if tv.l0_head != INVALID_BLOCK_NUMBER {
                    let mut br = StageRows {
                        result_code: 1,
                        oid: tv.l0_head,
                        ..StageRows::new(1, 2, rel.cast())
                    };
                    {
                        br.flush_result()?
                    };
                    let r_ok =
                        { href_page_takes(rel, part_id, tv.l0_head, br.rows.cast(), n, true) };
                    {
                        bl_unlock_rel_buf(br.detail)
                    };
                    room = r_ok?;
                }
                let can_pd = { slab_pdel_can_place(rel, &e, &tv, dels, ndel)? };
                if !room || !can_pd {
                    {
                        part_change_unlock_l0(rel, part_id);
                        *out = SIFT_L0_NO_ROOM;
                    }
                    return Ok(());
                }
                {
                    slab_widen_bounds_if_head(rel, &e, &tv, bounds)?
                };
            }
            let (guard, x, _ho2) = { slab_guard_setup(rel)? };
            let mut published = false;
            let mut head_ready = false;
            let mut edit = { init_slab_edit(part_id, key_lo, &mut published) };
            let run = (|| -> Result<(), SiftError> {
                let (slab_page, pend_page) =
                    { slab_alloc_and_begin(rel, guard, &tv, c"l0_href_append", x)? };
                let mut pd_pg: *mut c_char = ptr::null_mut();
                if tv.pd_head != INVALID_BLOCK_NUMBER {
                    let pb = pd_buf;
                    pd_buf = 0;
                    pd_pg = slab_pdel_place(rel, &e, &tv, dels, ndel, pb, x)?;
                } else {
                    let pd_blk = { slab_pdel_first(rel, x, pend_page, part_id, dels, ndel)? };
                    edit.set_pend_del = true;
                    edit.new_pend_del_blk = pd_blk;
                    edit.new_pend_del_pages = 1;
                    edit.new_pend_del_recs = ndel as u64;
                }
                let pg: *mut c_char = if tv.l0_head != INVALID_BLOCK_NUMBER {
                    let mut lb = l0_buf;
                    l0_buf = 0;
                    if lb == 0 {
                        lb = pin_blk(rel, tv.l0_head, 2)?;
                    }
                    crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, lb, false)?
                } else {
                    let nb = { pin_blk(rel, slab_page.blk, 0)? };
                    let p = { crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, nb, true)? };
                    {
                        sift_r3_pf_page_init_part(
                            p,
                            SIFT_PT_L0_SLAB,
                            slab_page.gen_id,
                            part_id as u32,
                        );
                        sift_l0_href_format(p, INVALID_BLOCK_NUMBER, 1, 0);
                    }
                    edit.set_l0_slab = true;
                    edit.new_l0_slab_blk = slab_page.blk;
                    edit.new_l0_pages = 1;
                    edit.new_l0_rows = u64::from(n);
                    {
                        edit_set_l0_bounds(&mut edit, false, None, bounds)
                    };
                    p
                };
                {
                    sift_l0_href_add(pg, refs, n)
                };
                if !pd_pg.is_null() {
                    let pd = { pd_pg.cast::<u8>().add(24) };
                    let (pflags, pnext, pmax) = {
                        (
                            *pd.add(4).cast::<u16>(),
                            *pd.add(12).cast::<u32>(),
                            *pd.add(24).cast::<u64>(),
                        )
                    };
                    let mut wr = StageRows::new(1, 9, rel.cast());
                    {
                        wr.flush_result()?
                    };
                    head_ready = (pflags
                        & (SIFT_PEND_DEL_SETTLED
                            | SIFT_PEND_DEL_WAITING
                            | SIFT_PEND_DEL_WAIT_SLAB))
                        == 0
                        && pnext == INVALID_BLOCK_NUMBER
                        && pmax >= 3
                        && (wr.oid & SIFT_PEND_DEL_WAIT_INDEX as u32) == 0;
                }
                {
                    crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 2, 0, false)?
                };
                if edit.set_l0_slab || edit.set_pend_del {
                    {
                        part_tail_commit_heads_inner(rel, &e, &tv, &edit)?
                    };
                }
                Ok(())
            })();
            if let Err(err_v) = run {
                let mut z = [0u8; 80];
                let mut cr = BuildRuntime {
                    kind: 2,
                    mode: 7,
                    state: z.as_mut_ptr().cast(),
                    ..Default::default()
                };
                cr.oid = ho;
                cr.result_code = l0_buf;
                {
                    cr.inspect()
                };
                cr.state = x.cast();
                cr.result_code = pd_buf;
                {
                    cr.inspect();
                    crate::f2::storage::build::bl::bl_guard_cmd(
                        guard,
                        ptr::null_mut(),
                        2,
                        published,
                    );
                    sift_host_free(x);
                    sift_host_free(guard);
                }
                return Err(err_v);
            }
            {
                crate::f2::storage::build::bl::bl_guard_cmd(guard, ptr::null_mut(), 1, false);
                sift_host_free(x);
                sift_host_free(guard);
            }
            if edit.set_l0_slab || edit.set_pend_del {
                let mut rr = StageRows::default();
                rr.kind = 1;
                rr.mode = 10;
                rr.relation = rel.cast();
                rr.value = part_id;
                rr.rows = key_lo.cast_mut().cast();
                {
                    rr.flush_result()?
                };
            } else {
                let mut rr = StageRows {
                    kind: 1,
                    mode: 11,
                    ..Default::default()
                };
                rr.count = i32::from(head_ready);
                rr.relation = rel.cast();
                rr.rows = (&raw const e).cast_mut().cast();
                rr.page = (&raw const tv).cast_mut().cast();
                {
                    rr.flush_result()?
                };
            }
            {
                part_change_unlock_l0(rel, part_id)
            };
            if edit.set_l0_slab {
                { host_result!(sift_r3_l0h_request_flush_try(rel, part_id, key_lo, false)) }?;
            }
            {
                *out = SIFT_L0_APPENDED
            };
            Ok(())
        })()
    }
}
