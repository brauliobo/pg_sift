use crate::c::sift_host_free;
use crate::f2::consts::RELKIND_INDEX;
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::core_f2::sift_vm_rmgr_active;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::part_tail_commit_heads_inner;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::consts::SIFT_L0_SLAB_ROOM;
use crate::f2::storage::build::bl::{StageRows, l0_batch_rows};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::batch_codec::sift_l0_encode_batches;
use crate::f2::storage::l0::delvec_wire::sift_l0_slab_sum_ok;
use crate::f2::storage::l0::ops::hot::lock_range_impl;
use crate::f2::storage::l0::ops::href::{
    SIFT_L0_APPENDED, SIFT_L0_MOVED, SIFT_L0_NO_ROOM, sift_r3_l0h_slab_is_href_try,
};
use crate::f2::storage::l0::ops::slab::sift_l0_slab_eff_limits;
use crate::f2::storage::l0::ops::{
    CL0Bounds, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, SIFT_PT_L0_SLAB,
    SIZEOF_L0_SLAB_HDR, sift_r3_l0_hot_is_dir_try,
};
use crate::f2::storage::l0::rowbuf::CRowBuf;
use crate::f2::storage::part::base::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_get_used, sift_r3_pf_page_init_part,
    sift_r3_pf_page_seal, sift_r3_pf_page_set_used,
};
use crate::f2::storage::root::stor::stor_rel_info;
use crate::guard::call_host;
pub use crate::storage::l0::ops::pg::href::*;
pub use crate::storage::l0::ops::pg::href_append::*;
pub use crate::storage::l0::ops::pg::href_io::*;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_host::SiftError;
/* ---- `l0_ffi/slab/{mod,hooks}.rs` hooks ---- */
pub unsafe fn sift_r3_l0c_slab_dropped_refs_conflict_try(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut r = StageRows::new(1, 0, rel.cast());
        unsafe { r.flush(err) }
    })
}

pub unsafe fn sift_r3_l0c_manifest_publish_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    d: *const CPartDesc,
    key_sig: u32,
    release: *const CExtent,
    nrelease: c_int,
    committed_out: &mut bool,
    is_table_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *committed_out = false;
            *is_table_out = stor_rel_info(rel, ptr::null_mut()).result_code != RELKIND_INDEX;
        }
        let mut edit = core::mem::zeroed::<CSiftManifestEdit>();
        edit.part_id = part_id;
        edit.key_lo = key_lo;
        edit.set_l0_slab = true;
        edit.new_l0_slab_blk = INVALID_BLOCK_NUMBER;
        edit.add_parts = d.cast();
        edit.nadd = i32::from(!d.is_null());
        edit.key_sig = key_sig;
        edit.committed = committed_out;
        edit.release = release;
        edit.nrelease = nrelease;
        let res = manifest_commit_inner(rel, &edit).map(|_| ());
        unit_to_status(res, err)
    }
}
unsafe fn slab_init_page(pg: *mut c_char, gen_num: u64, pid: u32, next: u32) {
    unsafe {
        sift_r3_pf_page_init_part(pg, SIFT_PT_L0_SLAB, gen_num, pid);
        let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
        (*sl).magic = SIFT_L0_SLAB_MAGIC;
        (*sl).link_blk = next;
        (*sl).min_xid = 0;
        (*sl).max_xid = 0;
    }
}
unsafe fn slab_place_batch(pg: *mut c_char, rec: *const c_char, pages: c_int, nrows: u32) {
    unsafe {
        let b_nrows = u32::from(l0_batch_rows(rec));
        let b_bytes = *rec.byte_add(4).cast::<u32>();
        let b_xmin = *rec.byte_add(8).cast::<u32>();
        let mut mp: u32 = 0;
        let mut fr: u32 = 0;
        {
            sift_l0_slab_eff_limits(&mut mp, &mut fr)
        };
        let fxid = sift_r3_l0h_xid_fxid_at(sift_r3_l0h_next_fxid(), b_xmin);
        let seal = (pages as u32) >= mp || nrows + b_nrows >= fr;
        {
            crate::f2::storage::build::bl::l0_write_batch_to_page(
                pg,
                rec,
                b_bytes,
                fxid,
                nrows + b_nrows,
                seal,
            );
        }
    }
}
unsafe fn lock_slab_buf(
    rel: *mut HostRel,
    blk: u32,
    pid: u32,
    excl: bool,
) -> Result<(c_int, *mut c_char), SiftError> {
    unsafe {
        let (buf, pg) = {
            crate::f2::storage::build::bl::bl_blk_open(
                rel,
                blk,
                if excl { 2 } else { 1 },
                true,
                pid,
                SIFT_PT_L0_SLAB,
            )?
        };
        let magic = *pg.byte_add(24).cast::<u32>();
        let used = sift_r3_pf_page_get_used(pg);
        if magic != SIFT_L0_SLAB_MAGIC
            || !{ sift_l0_slab_sum_ok(pg.cast(), false) }
            || used < SIZEOF_L0_SLAB_HDR
        {
            {
                bl_unlock_rel_buf(buf)
            };
            return Err(corrupt_err(format!(
                "Block {blk}: the slab of partition {pid} is damaged."
            )));
        }
        Ok((buf, pg))
    }
}
struct SlabChain {
    tail: u32,
    pages: c_int,
    rows: u32,
    sealed: bool,
    reverse: bool,
    live: bool,
}
unsafe fn slab_add_page(
    x: *mut u8,
    guard: *mut u8,
    rel: *mut HostRel,
    pid: u64,
    c: &mut SlabChain,
    rec: *const c_char,
    committed: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let m = crate::f2::storage::l0::del::pg::meta_new_inner(rel, guard.cast())?;
        let blk = m.blk;
        let pgen = m.gen_id;
        let b_nrows = u32::from(l0_batch_rows(rec));
        let nr = c.rows + b_nrows;
        let mut mp: u32 = 0;
        let mut fr: u32 = 0;
        {
            sift_l0_slab_eff_limits(&mut mp, &mut fr)
        };
        let seal = ((c.pages + 1) as u32) >= mp || nr >= fr;
        if c.reverse && { sift_vm_rmgr_active() } {
            let (buf, _) = crate::f2::storage::build::bl::bl_blk_open(rel, blk, 0, false, 0, 0)?;
            let xr = {
                crate::f2::storage::l0::ops::xlog::sift_r3_l0_xlog_append(
                    rel,
                    buf,
                    pgen,
                    pid as u32,
                    c.tail,
                    (c.pages + 1) as u16,
                    nr,
                    SIFT_L0_SLAB_REV,
                    true,
                    seal,
                    rec,
                )
            };
            {
                bl_unlock_rel_buf(buf)
            };
            xr?;
            c.tail = blk;
            c.pages += 1;
            return Ok(());
        }
        {
            crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 0, 0, false)?
        };
        let (new_buf, _) = crate::f2::storage::build::bl::bl_blk_open(rel, blk, 0, false, 0, 0)?;
        let pg = crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, new_buf, true)?;
        {
            slab_init_page(
                pg,
                pgen,
                pid as u32,
                if c.reverse {
                    c.tail
                } else {
                    INVALID_BLOCK_NUMBER
                },
            );
        }
        if c.reverse {
            let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
            (*sl).flags = SIFT_L0_SLAB_REV;
            (*sl).chain_pages = (c.pages + 1) as u16;
        }
        sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR);
        sift_r3_pf_page_seal(pg);
        slab_place_batch(pg, rec, c.pages + 1, c.rows);
        if !c.reverse {
            let (pb, _) = lock_slab_buf(rel, c.tail, pid as u32, true)?;
            let prev = crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, pb, false)?;
            {
                let sl = sift_r3_pf_page_data(prev).cast::<L0SlabPageHeader>();
                (*sl).link_blk = blk;
                (*sl).flags |= SIFT_L0_SLAB_SEALED;
                sift_r3_pf_page_seal(prev);
            }
        }
        {
            crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 3, 0, false)?
        };
        if !c.reverse {
            crate::f2::storage::build::bl::bl_guard_cmd(guard, ptr::null_mut(), 1, false);
            crate::f2::storage::build::bl::bl_guard_cmd(guard, rel, 0, false);
            *committed = true;
        }
        {
            crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 4, 0, false)?
        };
        c.tail = blk;
        c.pages += 1;
        Ok(())
    }
}

unsafe fn slab_place_or_add(
    x: *mut u8,
    guard: *mut u8,
    rel: *mut HostRel,
    pid: u64,
    c: &mut SlabChain,
    rec: *const c_char,
    anchor: u32,
    committed: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let b_nrows = u32::from(l0_batch_rows(rec));
        let b_bytes = *rec.byte_add(4).cast::<u32>();
        let mut buf: c_int = 0;
        let mut pg_ptr: *mut c_char = ptr::null_mut();
        if c.tail != INVALID_BLOCK_NUMBER {
            {
                crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 0, 0, false)?
            };
            let (b, p) = lock_slab_buf(rel, c.tail, pid as u32, true)?;
            buf = b;
            pg_ptr = p;
        }
        if buf != 0
            && ({ sift_r3_pf_page_get_used(pg_ptr) } as usize) + (b_bytes as usize)
                <= SIFT_PAGE_PAYLOAD
        {
            let mut mp: u32 = 0;
            let mut fr: u32 = 0;
            {
                sift_l0_slab_eff_limits(&mut mp, &mut fr)
            };
            let nr = c.rows + b_nrows;
            let seal = (c.pages as u32) >= mp || nr >= fr;
            if sift_vm_rmgr_active() {
                {
                    crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 5, 0, false)?
                };
                let xr = {
                    crate::f2::storage::l0::ops::xlog::sift_r3_l0_xlog_append(
                        rel,
                        buf,
                        0,
                        pid as u32,
                        INVALID_BLOCK_NUMBER,
                        c.pages as u16,
                        nr,
                        0,
                        false,
                        seal,
                        rec,
                    )
                };
                {
                    bl_unlock_rel_buf(buf)
                };
                xr?;
            } else {
                let pg = crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, buf, false)?;
                {
                    slab_place_batch(pg, rec, c.pages, c.rows);
                    crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 2, 0, false)?;
                }
            }
            if !c.reverse || c.tail == anchor {
                *committed = true;
            }
        } else {
            if buf != 0 {
                {
                    bl_unlock_rel_buf(buf)
                };
            }
            {
                crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 5, 0, false)?;
                slab_add_page(x, guard, rel, pid, c, rec, committed)?;
            }
        }
        c.rows += b_nrows;
        Ok(())
    }
}

pub unsafe fn sift_r3_l0c_slab_commit_batches_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    entry_raw: *const sift_f2_manifest::SiftPartitionEntry,
    tv_raw: *mut CSiftPartTailView,
    recs: *const *const c_char,
    lens: *const u32,
    nrecs: c_int,
    bounds: *const CL0Bounds,
    tail_io: *mut u32,
    pages_io: *mut c_int,
    rows_io: *mut u32,
    sealed_io: *mut bool,
    reverse: bool,
    committed: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut c = SlabChain {
                tail: *tail_io,
                pages: *pages_io,
                rows: *rows_io,
                sealed: *sealed_io,
                reverse,
                live: false,
            };
            let first = c.tail == INVALID_BLOCK_NUMBER;
            let anchor = c.tail;
            if !first && !bounds.is_null() {
                {
                    crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_part_tail_widen_bounds_try(
                        rel,
                        entry_raw.cast(),
                        tv_raw.cast(),
                        bounds,
                    )
                }?;
            }
            let (guard, x, ho) = slab_guard_setup(rel)?;
            let mut published = false;
            let run = (|| -> Result<(), SiftError> {
                let mut ab: u64 = 0;
                for i in 0..nrecs as usize {
                    {
                        slab_place_or_add(
                            x,
                            guard,
                            rel,
                            part_id,
                            &mut c,
                            *recs.add(i),
                            anchor,
                            committed,
                        )?
                    };
                    ab += u64::from(*lens.add(i));
                }
                if ab > 0 {
                    let mut pr = StageRows::new(1, 4, rel.cast());
                    pr.value = ab;
                    {
                        pr.flush_result()?
                    };
                }
                if c.reverse && c.tail != anchor {
                    let entry = &*entry_raw;
                    let tv = &*tv_raw;
                    let mut edit = core::mem::zeroed::<CSiftManifestEdit>();
                    edit.part_id = part_id;
                    edit.key_lo = key_lo;
                    edit.set_l0_slab = true;
                    edit.new_l0_slab_blk = c.tail;
                    edit.new_l0_pages = c.pages as u32;
                    edit.new_l0_rows = u64::from(c.rows);
                    edit.committed = &mut published;
                    {
                        crate::storage::l0::ops::pg::href_append::edit_set_l0_bounds(
                            &mut edit,
                            !first,
                            Some(tv),
                            bounds,
                        );
                    }
                    {
                        part_tail_commit_heads_inner(rel, entry, tv, &edit)?
                    };
                }
                Ok(())
            })();
            {
                slab_guard_teardown(guard, x, ho, published, committed, run.is_err())
            };
            run?;
            {
                *tail_io = c.tail;
                *pages_io = c.pages;
                *rows_io = c.rows;
                *sealed_io = c.sealed;
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
unsafe fn slab_chain_to_append(
    rel: *mut HostRel,
    pid: u64,
    head: u32,
) -> Result<SlabChain, SiftError> {
    if head == INVALID_BLOCK_NUMBER {
        return Ok(SlabChain {
            tail: INVALID_BLOCK_NUMBER,
            pages: 0,
            rows: 0,
            sealed: false,
            reverse: true,
            live: false,
        });
    }
    let mut is_dir = false;
    unsafe { sift_r3_l0_hot_is_dir_try(rel, head, &mut is_dir) }?;
    let mut is_href = false;
    if !is_dir {
        unsafe {
            sift_pg_base::host_result!(sift_r3_l0h_slab_is_href_try(rel, head, &mut is_href))
        }?;
    }
    if is_dir || is_href {
        return Ok(SlabChain {
            tail: INVALID_BLOCK_NUMBER,
            pages: 0,
            rows: 0,
            sealed: false,
            reverse: false,
            live: true,
        });
    }
    let mut c = SlabChain {
        tail: INVALID_BLOCK_NUMBER,
        pages: 0,
        rows: 0,
        sealed: false,
        reverse: true,
        live: false,
    };
    let mut blk = head;
    let mut steps: u32 = 0;
    while blk != INVALID_BLOCK_NUMBER {
        steps += 1;
        if steps > 1_000_000 {
            return Err(corrupt_err("the L0 slab chain loops".to_owned()));
        }
        let (buf, pg) = unsafe { lock_slab_buf(rel, blk, pid as u32, false)? };
        let sl = unsafe { pg.cast::<u8>().add(24).cast::<L0SlabPageHeader>() };
        let flags = unsafe { (*sl).flags };
        c.tail = blk;
        c.reverse = (flags & SIFT_L0_SLAB_REV) != 0;
        c.sealed = (flags & SIFT_L0_SLAB_SEALED) != 0;
        if c.reverse {
            c.pages = c_int::from(unsafe { (*sl).chain_pages });
            c.rows = unsafe { (*sl).chain_rows };
            bl_unlock_rel_buf(buf);
            break;
        }
        c.pages += 1;
        c.rows += u32::from(unsafe { (*sl).page_rows });
        blk = unsafe { (*sl).link_blk };
        bl_unlock_rel_buf(buf);
    }
    Ok(c)
}

pub unsafe fn sift_r3_l0c_slab_append_del_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    rows: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    bounds: *const CL0Bounds,
    dels: *const c_void,
    ndel: c_int,
    committed: &mut bool,
    out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        (|| -> Result<(), SiftError> {
            let rb = &*rows.cast::<CRowBuf>();
            let mut nrecs: c_int = 0;
            let mut recs: Vec<*mut crate::f2::storage::abi::granule::CStringInfoData> =
                vec![ptr::null_mut(); (rb.n as usize) + 1];
            let ok = sift_l0_encode_batches(rows, recs.as_mut_ptr().cast(), &mut nrecs);
            let mut res_code = SIFT_L0_NO_ROOM;
            let run = (|| -> Result<(), SiftError> {
                if ok && nrecs == 1 && { (*recs[0]).len } <= SIFT_L0_SLAB_ROOM as c_int {
                    let rec0 = (*recs[0]).data;
                    let mut e = sift_f2_manifest::SiftPartitionEntry::default();
                    if !lock_range_impl(rel, part_id, key_lo, key_hi, (&raw mut e).cast())? {
                        res_code = SIFT_L0_MOVED;
                    } else {
                        let mut tv = core::mem::zeroed::<CSiftPartTailView>();
                        part_tail_read_inner(rel, &e, &mut tv)?;
                        let c = slab_chain_to_append(rel, part_id, tv.l0_head)?;
                        let mut mp: u32 = 0;
                        let mut fr: u32 = 0;
                        {
                            sift_l0_slab_eff_limits(&mut mp, &mut fr)
                        };
                        let has_room = !c.sealed && ((c.pages + 1) as u32) <= mp;
                        let can_pd = {
                            crate::storage::l0::ops::pg::href_append::slab_pdel_can_place(
                                rel, &e, &tv, dels, ndel,
                            )?
                        };
                        if c.live || !has_room || !can_pd {
                            {
                                part_change_unlock_l0(rel, part_id)
                            };
                        } else {
                            {
                                crate::storage::l0::ops::pg::href_append::slab_widen_bounds_if_head(
                                    rel, &e, &tv, bounds,
                                )?;
                            }
                            let (guard, x, ho) = slab_guard_setup(rel)?;
                            let mut published = false;
                            let mut fused = false;
                            let mut edit = {
                                crate::storage::l0::ops::pg::href_append::init_slab_edit(
                                    part_id,
                                    key_lo,
                                    &mut published,
                                )
                            };
                            let inner = (|| -> Result<(), SiftError> {
                                let (sp, pp) = {
                                    crate::storage::l0::ops::pg::href_append::slab_alloc_and_begin(
                                        rel,
                                        guard,
                                        &tv,
                                        c"l0_slab_append",
                                        x,
                                    )?
                                };
                                if tv.pd_head != INVALID_BLOCK_NUMBER {
                                    let _ = slab_pdel_place(rel, &e, &tv, dels, ndel, 0, x)?;
                                }
                                let b_nrows = u32::from(l0_batch_rows(rec0));
                                let b_bytes = *rec0.byte_add(4).cast::<u32>();
                                if tv.l0_head == INVALID_BLOCK_NUMBER {
                                    let (nb, _) = crate::f2::storage::build::bl::bl_blk_open(
                                        rel, sp.blk, 0, false, 0, 0,
                                    )?;
                                    let pg = crate::f2::storage::build::bl::bl_xlog_cmd(
                                        rel, x, 1, nb, true,
                                    )?;
                                    slab_init_page(
                                        pg,
                                        sp.gen_id,
                                        part_id as u32,
                                        INVALID_BLOCK_NUMBER,
                                    );
                                    let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
                                    (*sl).flags = SIFT_L0_SLAB_REV;
                                    (*sl).chain_pages = 1;
                                    sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR);
                                    sift_r3_pf_page_seal(pg);
                                    slab_place_batch(pg, rec0, 1, 0);
                                    edit.set_l0_slab = true;
                                    edit.new_l0_slab_blk = sp.blk;
                                    edit.new_l0_pages = 1;
                                    edit.new_l0_rows = u64::from(b_nrows);
                                    {
                                        crate::storage::l0::ops::pg::href_append::edit_set_l0_bounds(
                                            &mut edit, false, None, bounds,
                                        );
                                    }
                                    fused = true;
                                } else {
                                    let (buf, pg) =
                                        lock_slab_buf(rel, c.tail, part_id as u32, true)?;
                                    if ({ sift_r3_pf_page_get_used(pg) } as usize)
                                        + (b_bytes as usize)
                                        <= SIFT_PAGE_PAYLOAD
                                    {
                                        let rpg = {
                                            crate::f2::storage::build::bl::bl_xlog_cmd(
                                                rel, x, 1, buf, false,
                                            )?
                                        };
                                        {
                                            slab_place_batch(rpg, rec0, c.pages, c.rows)
                                        };
                                        fused = true;
                                    } else {
                                        {
                                            bl_unlock_rel_buf(buf)
                                        };
                                    }
                                }
                                if fused && tv.pd_head == INVALID_BLOCK_NUMBER {
                                    let pd_blk = slab_pdel_first(rel, x, pp, part_id, dels, ndel)?;
                                    edit.set_pend_del = true;
                                    edit.new_pend_del_blk = pd_blk;
                                    edit.new_pend_del_pages = 1;
                                    edit.new_pend_del_recs = ndel as u64;
                                }
                                if fused {
                                    crate::f2::storage::build::bl::bl_xlog_cmd(
                                        rel, x, 2, 0, false,
                                    )?;
                                    if !edit.set_l0_slab {
                                        *committed = true;
                                    }
                                    if edit.set_l0_slab || edit.set_pend_del {
                                        {
                                            part_tail_commit_heads_inner(rel, &e, &tv, &edit)?
                                        };
                                    }
                                }
                                Ok(())
                            })();
                            {
                                slab_guard_teardown(
                                    guard,
                                    x,
                                    ho,
                                    published,
                                    committed,
                                    inner.is_err(),
                                )
                            };
                            inner?;
                            if fused && ndel > 0 {
                                let mut rr = StageRows {
                                    rows: key_lo.cast_mut().cast(),
                                    ..StageRows::new(1, 10, rel.cast())
                                };
                                rr.value = part_id;
                                {
                                    rr.flush_result()?
                                };
                            }
                            {
                                part_change_unlock_l0(rel, part_id)
                            };
                            if fused && edit.set_l0_slab {
                                call_host(|eb| {
                                    sift_r3_l0h_request_flush_try(rel, part_id, key_lo, false, eb)
                                })?;
                            }
                            res_code = if fused {
                                SIFT_L0_APPENDED
                            } else {
                                SIFT_L0_NO_ROOM
                            };
                        }
                    }
                }
                Ok(())
            })();
            for i in 0..nrecs.max(0) as usize {
                if !recs[i].is_null() {
                    {
                        if !(*recs[i]).data.is_null() {
                            sift_host_free((*recs[i]).data);
                        }
                        sift_host_free(recs[i]);
                    }
                }
            }
            run?;
            {
                *out = res_code
            };
            Ok(())
        })()
    }
}
