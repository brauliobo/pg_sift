use crate::common::host_out;
use crate::common::{corrupt_index_err, pg_alloc_u8 as pg_alloc, pg_free};
use crate::consts::{SIFT_BLCKSZ, SIFT_LANES, SIFT_PAGE_DATA_OFFSET};
use crate::store::shims::{
    sift_f1lt_check_interrupts_try, sift_f1lt_copy_data_page_try, sift_f1lt_flag_chains_try,
    sift_f1lt_lane_refresh_try, sift_f1lt_lane_verify_cb_try, sift_f1lt_read_next_blk_try,
    sift_f1lt_read_wbuf_hdr_try, sift_f1lt_rel_nblocks_try, sift_f1lt_seal_open_try,
    sift_f1lt_set_page_used,
};
use crate::store::store::rel_name;
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;
const EDIT_HEAD_FRAGS: usize = 6;
const EDIT_APPEND_FRAGS: usize = 4;
const EDIT_GAP: usize = 4;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLaneData {
    pub head: u32,
    pub tail: u32,
    pub npages: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWbufHeaderData {
    pub generation: u64,
    pub lanes: [CSiftLaneData; SIFT_LANES],
}
sift_pg_base::from_zeros!(CSiftWbufHeaderData);
const _: () = assert!(size_of::<CSiftWbufHeaderData>() == 104);
pub unsafe extern "C" fn sift_lane_init_page(page: *mut u8, hdrsize: usize) {
    unsafe {
        let data = page.add(SIFT_PAGE_DATA_OFFSET);
        ptr::write_bytes(data, 0, hdrsize);
        ptr::write_unaligned(data.cast::<u32>(), INVALID_BLOCK_NUMBER);
        sift_f1lt_set_page_used(page, hdrsize as u32);
    }
}
pub unsafe fn sift_lane_init_header(page: *mut u8, generation: u64, first: u32, nlanes: i32) {
    let mut hdr = CSiftWbufHeaderData {
        generation,
        lanes: [CSiftLaneData {
            head: INVALID_BLOCK_NUMBER,
            tail: INVALID_BLOCK_NUMBER,
            npages: 0,
        }; SIFT_LANES],
    };
    let nl = (nlanes.max(0) as usize).min(SIFT_LANES);
    for (l, slot) in hdr.lanes.iter_mut().enumerate().take(nl) {
        let blk = first + l as u32;
        *slot = CSiftLaneData {
            head: blk,
            tail: blk,
            npages: 1,
        };
    }
    unsafe {
        ptr::write_unaligned(
            page.add(SIFT_PAGE_DATA_OFFSET)
                .cast::<CSiftWbufHeaderData>(),
            hdr,
        );
        sift_f1lt_set_page_used(page, size_of::<CSiftWbufHeaderData>() as u32);
    }
}
pub unsafe extern "C" fn sift_lane_npages(hdr: *const CSiftWbufHeaderData) -> u32 {
    let h = unsafe { &*hdr };
    h.lanes.iter().map(|l| l.npages).sum()
}
pub unsafe fn sift_lane_swap_active(dir: *mut u8, sealed: u64, fresh: *const CSiftSegEntry) {
    unsafe {
        let nsegs_p = dir.add(4).cast::<u16>();
        let nsegs = usize::from(*nsegs_p);
        let segs = dir.add(8).cast::<CSiftSegEntry>();
        for i in 0..nsegs {
            let s = &mut *segs.add(i);
            if s.generation == sealed {
                s.kind = SiftSegKind::WbufSealed as u8;
            }
        }
        *segs.add(nsegs) = *fresh;
        *nsegs_p = (nsegs + 1) as u16;
    }
}
pub unsafe extern "C" fn sift_rs_f1_edit_regions(
    page: *const u8,
    before: *const u8,
    headlen: usize,
    old_lower: u16,
    new_lower: u16,
    extra_off: usize,
    extra_len: usize,
    extra: *const u8,
    frag_out: *mut [u16; 2],
) -> i32 {
    unsafe {
        let (pg, bef) = (
            slice::from_raw_parts(page, SIFT_BLCKSZ),
            slice::from_raw_parts(before, headlen),
        );
        fn delta(
            after: &[u8],
            before_opt: Option<&[u8]>,
            off: usize,
            cap: usize,
            out: &mut Vec<[u16; 2]>,
        ) {
            let changed = |i: usize| -> bool {
                let b = before_opt.map_or(0, |s| s[i]);
                after[i] != b
            };
            let mut len = after.len();
            while len > 0 && !changed(len - 1) {
                len -= 1;
            }
            let (mut nf, mut i) = (0usize, 0usize);
            while i < len {
                if !changed(i) {
                    i += 1;
                    continue;
                }
                let mut end = i + 1;
                if nf == cap - 1 {
                    end = len;
                } else {
                    let mut j = end;
                    while j < len && j - end <= EDIT_GAP {
                        if changed(j) {
                            end = j + 1;
                        }
                        j += 1;
                    }
                }
                out.push([(off + i) as u16, (end - i) as u16]);
                nf += 1;
                i = end;
            }
        }
        let mut frags: Vec<[u16; 2]> = Vec::with_capacity(EDIT_HEAD_FRAGS + 1 + EDIT_APPEND_FRAGS);
        delta(&pg[..headlen], Some(bef), 0, EDIT_HEAD_FRAGS, &mut frags);
        if extra_len > 0 {
            if extra_off + extra_len <= usize::from(old_lower) {
                let ex = slice::from_raw_parts(extra, extra_len);
                delta(
                    &pg[extra_off..extra_off + extra_len],
                    Some(ex),
                    extra_off,
                    1,
                    &mut frags,
                );
            } else {
                frags.push([extra_off as u16, extra_len as u16]);
            }
        }
        if new_lower > old_lower {
            let (lo, hi) = (usize::from(old_lower), usize::from(new_lower));
            delta(&pg[lo..hi], None, lo, EDIT_APPEND_FRAGS, &mut frags);
        }
        for (idx, f) in frags.iter().enumerate() {
            *frag_out.add(idx) = *f;
        }
        frags.len() as i32
    }
}
pub(crate) unsafe fn sift_rs_f1_blocks_to_extents(
    blks: *mut u32,
    nb: i32,
    header: u32,
    n_out: *mut i32,
    ext_out: *mut *mut CSiftExtent,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut v: Vec<u32> = Vec::with_capacity((nb.max(0) as usize) + 1);
        if nb > 0 && !blks.is_null() {
            v.extend_from_slice(slice::from_raw_parts(blks, nb as usize));
        }
        v.push(header);
        pg_free(blks);
        v.sort_unstable();
        let mut exts: Vec<CSiftExtent> = Vec::with_capacity(v.len());
        for blk in v {
            if let Some(last) = exts.last_mut()
                && last.start + last.nblocks == blk
            {
                last.nblocks += 1;
            } else {
                exts.push(CSiftExtent {
                    start: blk,
                    nblocks: 1,
                });
            }
        }
        let out_p = pg_alloc(
            ptr::null_mut(),
            exts.len().max(1) * size_of::<CSiftExtent>(),
            false,
        )?
        .cast::<CSiftExtent>();
        sift_pg_base::guard::write_slice(out_p, exts.as_ref());
        *n_out = exts.len() as i32;
        *ext_out = out_p;
        Ok(())
    }
}
fn lane_step(index: *mut HostRel, generation: u64, steps: &mut u32) -> Result<(), SiftError> {
    sift_pg_base::host_result!(sift_f1lt_check_interrupts_try())?;
    *steps += 1;
    if *steps > 1024 {
        let nb = host_out(0u32, |output, err| unsafe {
            sift_f1lt_rel_nblocks_try(index, output, err)
        })?;
        if *steps > nb {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("A lane of write buffer {generation} is a cycle."),
            ));
        }
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_lane_blocks(
    index: *mut HostRel,
    entry: *const CSiftSegEntry,
    n_out: *mut i32,
    blks_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let e = &*entry;
            let hdr = host_out(CSiftWbufHeaderData::default(), |output, err| {
                sift_f1lt_read_wbuf_hdr_try(index, e, &mut *output, &mut *err)
            })?;
            let mut blks: Vec<u32> = Vec::with_capacity(64);
            let mut steps = 0u32;
            for l in 0..SIFT_LANES {
                let mut blk = hdr.lanes[l].head;
                while blk != INVALID_BLOCK_NUMBER {
                    lane_step(index, e.generation, &mut steps)?;
                    blks.push(blk);
                    let mut next = INVALID_BLOCK_NUMBER;
                    sift_pg_base::host_result!(sift_f1lt_read_next_blk_try(
                        index,
                        blk,
                        e.generation,
                        &mut next
                    ))?;
                    blk = next;
                }
            }
            let out_p = pg_alloc(ptr::null_mut(), blks.len().max(1) * size_of::<u32>(), false)?
                .cast::<u32>();
            sift_pg_base::guard::write_slice(out_p, blks.as_ref());
            *n_out = blks.len() as i32;
            *blks_out = out_p;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub(crate) unsafe fn sift_rs_f1_lane_verify(
    index: *mut HostRel,
    entry: *const CSiftSegEntry,
    hdrsize: usize,
    check: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        {
            let e = &*entry;
            let hdr = host_out(CSiftWbufHeaderData::default(), |output, err| {
                sift_f1lt_read_wbuf_hdr_try(index, e, &mut *output, err)
            })?;
            if hdr.generation != e.generation {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!(
                        "Write buffer header of segment {} carries generation {}.",
                        e.generation, hdr.generation
                    ),
                ));
            }
            let mut page = [0u8; SIFT_BLCKSZ];
            let rel_nb = host_out(0u32, |output, err| {
                sift_f1lt_rel_nblocks_try(index, output, err)
            })?;
            for l in 0..SIFT_LANES {
                let mut blk = hdr.lanes[l].head;
                if blk == INVALID_BLOCK_NUMBER {
                    return Err(corrupt_index_err(
                        format!("sift index \"{}\" is corrupted", rel_name(index)),
                        format!("Lane {l} of write buffer {} has no pages.", e.generation),
                    ));
                }
                let mut npages = 0u32;
                while blk != INVALID_BLOCK_NUMBER {
                    if npages > rel_nb {
                        return Err(corrupt_index_err(
                            format!("sift index \"{}\" is corrupted", rel_name(index)),
                            format!("Lane {l} of write buffer {} is a cycle.", e.generation),
                        ));
                    }
                    crate::guard::call_host(|eb2| {
                        {
                            sift_f1lt_copy_data_page_try(
                                index,
                                blk,
                                e.generation,
                                hdrsize,
                                page.as_mut_ptr(),
                                eb2,
                            )
                        }
                    })?;
                    sift_pg_base::host_result!(sift_f1lt_lane_verify_cb_try(
                        check,
                        arg,
                        page.as_mut_ptr(),
                        blk
                    ))?;
                    blk =
                        ptr::read_unaligned(page.as_ptr().add(SIFT_PAGE_DATA_OFFSET).cast::<u32>());
                    npages += 1;
                }
                if npages < hdr.lanes[l].npages {
                    return Err(corrupt_index_err(
                        format!("sift index \"{}\" is corrupted", rel_name(index)),
                        format!(
                            "Lane {l} of write buffer {} has {npages} pages, its header {}.",
                            e.generation, hdr.lanes[l].npages
                        ),
                    ));
                }
            }
            Ok(())
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_lane_flag_chains(
    index: *mut HostRel,
    entry: *const CSiftSegEntry,
    whole: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_f1lt_flag_chains_try(index, entry, whole, eb))
    }
}
pub(crate) struct SiftRsF1LaneSealOpenArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) rotate: bool,
    pub(crate) force: bool,
    pub(crate) hdrsize: usize,
    pub(crate) format: u16,
    pub(crate) flags: u16,
    pub(crate) limit: u32,
    pub(crate) has_records: *const c_void,
    pub(crate) sealed_out: *mut CSiftSegEntry,
    pub(crate) gen_out: *mut u64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f1_lane_seal_open(
    SiftRsF1LaneSealOpenArgs {
        index,
        rotate,
        force,
        hdrsize,
        format,
        flags,
        limit,
        has_records,
        sealed_out,
        gen_out,
        err,
    }: SiftRsF1LaneSealOpenArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f1lt_seal_open_try(crate::lane::write::F1ltSealOpenRsArgs {
                index,
                rotate,
                force,
                hdrsize,
                format,
                flags,
                limit,
                has_records,
                sealed_out,
                gen_out,
                err: eb,
            })
        })
    }
}
pub(crate) struct SiftRsF1LaneRefreshArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) hash: u32,
    pub(crate) what: *const c_char,
    pub(crate) hdrsize: usize,
    pub(crate) format: u16,
    pub(crate) flags: u16,
    pub(crate) make_room: *const c_void,
    pub(crate) gen_out: *mut u64,
    pub(crate) hdr_blk_out: *mut u32,
    pub(crate) seg_format_out: *mut u16,
    pub(crate) tail_out: *mut u32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f1_lane_refresh(
    SiftRsF1LaneRefreshArgs {
        index,
        hash,
        what,
        hdrsize,
        format,
        flags,
        make_room,
        gen_out,
        hdr_blk_out,
        seg_format_out,
        tail_out,
        err,
    }: SiftRsF1LaneRefreshArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f1lt_lane_refresh_try(crate::lane::write::F1ltLaneRefreshRsArgs {
                index,
                hash,
                what,
                hdrsize,
                format,
                flags,
                make_room,
                gen_out,
                hdr_blk_out,
                seg_format_out,
                tail_out,
                err: eb,
            })
        })
    }
}
