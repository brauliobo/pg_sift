use super::{
    INVALID_BLOCK_NUMBER, corrupt_err, sift_r3_alloc_size_valid, sift_r3_current_mcxt, try_alloc,
};
use crate::f2::manifest::CSiftExtent;
use crate::host::{
    sift_rs_vis_blocks_allvisible, sift_rs_vis_filter_page, sift_rs_vis_range_allvisible,
    sift_rs_vis_stream_begin, sift_vis_stream_end,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{Ordering, fence};
use sift_abi::HostRel;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::io::{SIFT_EXTLIST_CAP, decode_extlist_page, format_extlist_page};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftVis;
use sift_pg_base::host_result;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVisF2Guard {
    pub index: *mut HostRel,
    pub scan_ver: u64,
    pub checked_ver: u64,
    pub part_id: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub part_gen: u64,
    pub dv_gen: u64,
    pub dv_blk: u32,
    pub dv_len: u32,
    pub moved: bool,
    pub remapped: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct DirtyBlocks {
    blks: *const u32,
    n: c_int,
    i: c_int,
}
use crate::manifest::fm::{
    SiftR3ExtlistChainReadTryArgs, SiftR3ExtlistChainWriteTryArgs, SiftR3VisF2PartTryArgs,
    sift_r3_extlist_chain_read_try, sift_r3_extlist_chain_write_try, sift_r3_vis_dv_stream_len_try,
    sift_r3_vis_f2_desc_try, sift_r3_vis_f2_manifest_now_try, sift_r3_vis_f2_part_try,
    sift_r3_vis_part_unchanged_try,
};
/* ---- extent.c ---- */
pub(crate) unsafe fn sift_rs_extlist_fill_page(
    img: *mut u8,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    from: c_int,
    cnt: c_int,
    next: u32,
) {
    unsafe {
        let buf = &mut *img.cast::<[u8; BLCKSZ]>();
        let pairs: Vec<(u32, u32)> = if cnt > 0 && !ext.is_null() {
            let slice = core::slice::from_raw_parts(ext.add(from as usize), cnt as usize);
            slice.iter().map(|e| (e.start, e.nblocks)).collect()
        } else {
            Vec::new()
        };
        let _ = format_extlist_page(buf, part_gen, part_id, &pairs, next);
    }
}
pub(crate) struct SiftRsExtlistDecodePageArgs<'a0, 'a1, 'a2> {
    pub(crate) blk: u32,
    pub(crate) page: *const u8,
    pub(crate) part_gen: u64,
    pub(crate) n: c_int,
    pub(crate) out_ext: *mut CSiftExtent,
    pub(crate) out_pages: *mut u32,
    pub(crate) got: &'a0 mut c_int,
    pub(crate) np: &'a1 mut c_int,
    pub(crate) next_out: &'a2 mut u32,
}
pub(crate) unsafe fn sift_rs_extlist_decode_page(
    SiftRsExtlistDecodePageArgs {
        blk,
        page,
        part_gen,
        n,
        out_ext,
        out_pages,
        got,
        np,
        next_out,
    }: SiftRsExtlistDecodePageArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (buf, cur_got) = (&*page.cast::<[u8; BLCKSZ]>(), *got);
        let remaining = (n - cur_got).max(0) as usize;
        let (next_blk, exts) = decode_extlist_page(blk, buf, part_gen, remaining)?;
        {
            let dst = core::slice::from_raw_parts_mut(out_ext.add(cur_got as usize), exts.len());
            for (d, (start, nblocks)) in dst.iter_mut().zip(exts.iter().copied()) {
                *d = CSiftExtent { start, nblocks };
            }
            *got = cur_got + exts.len() as c_int;
            let cur_np = *np;
            if !out_pages.is_null() {
                *out_pages.add(cur_np as usize) = blk;
            }
            *np = cur_np + 1;
            *next_out = next_blk;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_extlist_write_guarded(
    rel: *mut HostRel,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    n: c_int,
    guard: *mut sift_abi::HostBuildGuard,
    out_head: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let head = sift_pg_base::guard::host_out(INVALID_BLOCK_NUMBER, |output, eb| {
            sift_r3_extlist_chain_write_try(SiftR3ExtlistChainWriteTryArgs {
                rel,
                n,
                cap: SIFT_EXTLIST_CAP as c_int,
                guard,
                part_gen,
                part_id,
                ext,
                out_head: output,
                err: eb,
            })
        })?;
        *out_head = head;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsExtlistReadArgs {
    pub rel: *mut HostRel,
    pub head: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub n: c_int,
    pub pages: *mut *mut u32,
    pub npages: *mut c_int,
    pub out_ext: *mut *mut CSiftExtent,
}
pub unsafe fn sift_rs_extlist_read(
    SiftRsExtlistReadArgs {
        rel,
        head,
        part_gen,
        part_id,
        n,
        pages,
        npages,
        out_ext,
    }: SiftRsExtlistReadArgs,
) -> Result<(), SiftError> {
    unsafe {
        let count = n.max(1) as usize;
        if n < 0 || !sift_r3_alloc_size_valid(count * size_of::<CSiftExtent>()) {
            return Err(corrupt_err(format!(
                "The part {part_gen} names {n} extents, more than one allocation holds."
            )));
        }
        let cx = sift_r3_current_mcxt();
        let ext_buf: *mut CSiftExtent =
            try_alloc(cx, count * size_of::<CSiftExtent>(), false, false)?.cast();
        let pages_buf: *mut u32 = if pages.is_null() {
            ptr::null_mut()
        } else {
            let p: *mut u32 = try_alloc(cx, count * size_of::<u32>(), false, false)?.cast();
            *pages = p;
            p
        };
        let mut got: c_int = 0;
        let np: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
            sift_r3_extlist_chain_read_try(SiftR3ExtlistChainReadTryArgs {
                rel,
                head,
                part_gen,
                part_id,
                n,
                out_ext: ext_buf,
                out_pages: pages_buf,
                out_got: &mut got,
                out_np: output,
                err: eb,
            })
        })?;
        if got != n {
            return Err(corrupt_err(format!(
                "The extent list of part {part_gen} holds {got} extents, its header says {n}."
            )));
        }
        sift_pg_base::guard::write_opt(npages, np);
        *out_ext = ext_buf;
        Ok(())
    }
}
/* ---- vis.c ---- */
pub unsafe extern "C" fn sift_vis_f2_begin(
    g: *mut CSiftVisF2Guard,
    index: *mut HostRel,
    manifest_ver: u64,
) {
    unsafe {
        *g = CSiftVisF2Guard {
            index,
            scan_ver: manifest_ver,
            checked_ver: 0,
            part_id: 0,
            key_lo: [0u8; SIFT_BOUND_BYTES],
            part_gen: 0,
            dv_gen: 0,
            dv_blk: 0,
            dv_len: 0,
            moved: false,
            remapped: false,
        };
    }
}
pub unsafe fn sift_rs_vis_f2_part(
    g: *mut CSiftVisF2Guard,
    e: *const c_void,
    d: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let guard = &mut *g;
        sift_pg_base::guard::call_host(|__err| {
            sift_r3_vis_f2_part_try(SiftR3VisF2PartTryArgs {
                index: guard.index,
                e: e.cast(),
                d: d.cast(),
                out_part_id: &mut guard.part_id,
                out_key_lo: guard.key_lo.as_mut_ptr(),
                out_part_gen: &mut guard.part_gen,
                out_dv_gen: &mut guard.dv_gen,
                out_dv_blk: &mut guard.dv_blk,
                out_dv_len: &mut guard.dv_len,
                out_moved: &mut guard.moved,
                err: __err,
            })
        })?;
        guard.checked_ver = guard.scan_ver;
        guard.remapped = false;
        Ok(())
    }
}
pub unsafe fn sift_rs_vis_f2_manifest_now(
    index: *mut HostRel,
    out_ver: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let ver = sift_pg_base::guard::host_out(0u64, |output, eb| {
            sift_r3_vis_f2_manifest_now_try(index, output, eb)
        })?;
        *out_ver = ver;
        Ok(())
    }
}
pub unsafe fn sift_rs_vis_f2_desc(
    g: *mut CSiftVisF2Guard,
    d: *const c_void,
) -> Result<(), SiftError> {
    let guard = unsafe { &mut *g };
    if d.is_null() {
        guard.part_gen = 0;
        guard.moved = true;
        return Ok(());
    }
    unsafe {
        host_result!(sift_r3_vis_f2_desc_try(
            guard.index,
            guard.scan_ver,
            d.cast(),
            g
        ))
    }?;
    Ok(())
}
fn vis_f2_current_inner(g: &mut CSiftVisF2Guard) -> Result<bool, SiftError> {
    unsafe {
        if g.moved {
            return Ok(false);
        }
        if g.dv_len != 0 {
            let mut cur_len = 0u32;
            sift_r3_vis_dv_stream_len_try(g.index, g.dv_blk, &mut cur_len)?;
            g.moved = cur_len != g.dv_len;
        }
        fence(Ordering::Acquire);
        let now = sift_pg_base::guard::host_out(0u64, |output, eb| {
            sift_r3_vis_f2_manifest_now_try(g.index, output, eb)
        })?;
        if !g.moved && now != g.checked_ver {
            let same = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_r3_vis_part_unchanged_try(
                    g.index,
                    g.part_id,
                    g.key_lo.as_ptr(),
                    g.part_gen,
                    g.dv_gen,
                    output,
                    eb,
                )
            })?;
            g.moved = !same;
            g.checked_ver = now;
        }
        Ok(!g.moved)
    }
}
pub fn sift_rs_vis_f2_current(
    g: &mut CSiftVisF2Guard,
    out_cur: &mut bool,
) -> Result<(), SiftError> {
    let cur = vis_f2_current_inner(g)?;
    *out_cur = cur;
    Ok(())
}
unsafe extern "C" fn dirty_next(arg: *mut c_void) -> u32 {
    unsafe {
        let d = &mut *arg.cast::<DirtyBlocks>();
        if d.i < d.n {
            let blk = *d.blks.add(d.i as usize);
            d.i += 1;
            blk
        } else {
            INVALID_BLOCK_NUMBER
        }
    }
}
unsafe fn filter_run(
    v: *mut c_void,
    tids: *const u64,
    cand: &[(u32, u16)],
    sel: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
        let blk = cand[0].0;
        for &(_, row) in cand {
            let off = ((*tids.add(usize::from(row))) & 0xFFFF) as usize;
            if off == 0 || off > SIFT_OFFMASK_WORDS * 64 {
                return Err(corrupt_err(format!(
                    "A row of block {blk} names the heap offset {off}."
                )));
            }
            offmask[(off - 1) / 64] |= 1u64 << ((off - 1) % 64);
        }
        let _: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
            sift_rs_vis_filter_page(v.cast::<CSiftVis>(), blk, offmask.as_mut_ptr(), output, eb)
        })?;
        for &(_, row) in cand {
            let off = ((*tids.add(usize::from(row))) & 0xFFFF) as usize;
            if ((offmask[(off - 1) / 64] >> ((off - 1) % 64)) & 1) == 0 {
                let r = usize::from(row);
                *sel.add(r >> 6) &= !(1u64 << (r & 63));
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsVisF2GranuleFilterArgs<'a0> {
    pub v: *mut CSiftVis,
    pub g: *mut CSiftVisF2Guard,
    pub tid_min: u64,
    pub tid_max: u64,
    pub tids: *const u64,
    pub nrows: u16,
    pub sel: *mut u64,
    pub out_left: &'a0 mut u16,
}
pub unsafe fn sift_rs_vis_f2_granule_filter(
    SiftRsVisF2GranuleFilterArgs {
        v,
        g,
        tid_min,
        tid_max,
        tids,
        nrows,
        sel,
        out_left,
    }: SiftRsVisF2GranuleFilterArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let vis_ptr = v.cast::<CSiftVis>();
        let guard = &mut *g;
        let range_av = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_rs_vis_range_allvisible(
                vis_ptr,
                (tid_min >> 16) as u32,
                (tid_max >> 16) as u32,
                output,
                eb,
            )
        })?;
        let fast_ok = if range_av {
            vis_f2_current_inner(guard)?
        } else {
            false
        };
        let nwords = usize::from(nrows).div_ceil(64);
        if !fast_ok {
            let mut cand: Vec<(u32, u16)> = Vec::new();
            for w in 0..nwords {
                let mut m = *sel.add(w);
                while m != 0 {
                    let tz = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let r = w * 64 + tz;
                    let blk = ((*tids.add(r)) >> 16) as u32;
                    cand.push((blk, r as u16));
                }
            }
            cand.sort_unstable();
            let blks: Vec<u32> = cand.iter().map(|c| c.0).collect();
            let mut bits = vec![0u64; cand.len().div_ceil(64) + 1];
            host_result!(sift_rs_vis_blocks_allvisible(
                vis_ptr,
                blks.as_ptr(),
                blks.len() as u32,
                bits.as_mut_ptr()
            ))?;
            if !vis_f2_current_inner(guard)? {
                for w in &mut bits[..cand.len().div_ceil(64)] {
                    *w = 0;
                }
            }
            let mut dirty: Vec<u32> = Vec::new();
            for (i, &(blk, _)) in cand.iter().enumerate() {
                if ((bits[i / 64] >> (i % 64)) & 1) == 0 && (i == 0 || blk != cand[i - 1].0) {
                    dirty.push(blk);
                }
            }
            let own_stream = (*vis_ptr).stream.is_null() && dirty.len() > 1;
            let mut db = DirtyBlocks {
                blks: dirty.as_ptr(),
                n: dirty.len() as c_int,
                i: 0,
            };
            if own_stream {
                sift_pg_base::host_result!(sift_rs_vis_stream_begin(
                    vis_ptr,
                    dirty_next,
                    (&raw mut db).cast(),
                    false
                ))?;
            }
            let mut run_res = Ok(());
            let mut i = 0usize;
            while i < cand.len() {
                let mut j = i + 1;
                while j < cand.len() && cand[j].0 == cand[i].0 {
                    j += 1;
                }
                if ((bits[i / 64] >> (i % 64)) & 1) == 0
                    && let Err(e) = filter_run(v.cast(), tids, &cand[i..j], sel)
                {
                    run_res = Err(e);
                    break;
                }
                i = j;
            }
            if own_stream {
                sift_vis_stream_end(vis_ptr);
            }
            run_res?;
        }
        let mut left = 0u16;
        for w in 0..nwords {
            left += (*sel.add(w)).count_ones() as u16;
        }
        *out_left = left;
        Ok(())
    }
}
