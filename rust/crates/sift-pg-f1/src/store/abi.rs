use crate::store::directory_exports::sift_dir_free;
use crate::store::fl::try_freelist_walk;
use crate::store::ops::prelude::*;
use crate::store::ops::{
    CSiftDirChange, CSiftDirSnapshot, MAX_LOCKED_ALLOCATION_BLOCKS, SIFT_FREELIST_CAP,
    SIFT_META_OFF_ANALYZER_HASH, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_FLAGS, SIFT_META_OFF_HWM,
    SIFT_META_OFF_MINOR, SIFT_META_OFF_NEXT_GEN, dir_is_chained, dir_ptr, fl_used, meta_ptr,
    try_dir_read, try_lock_dir_alone, try_lock_meta, try_meta_update,
};
use crate::store::upd_run::{try_dir_update, try_store_update};
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn f1c_init_new_pages_rs(
    index: *mut sift_abi::HostRel,
    first: u32,
    n: u32,
    ptype: u16,
    generation: u64,
    bufs: *mut i32,
) -> Result<(), SiftError> {
    let mut tmpl = vec![0u8; SIFT_BLCKSZ];
    page_init_img(tmpl.as_mut_ptr(), ptype, generation);
    let mut srcs = [tmpl.as_mut_ptr(); MAX_LOCKED_ALLOCATION_BLOCKS as usize];
    let cnt = n as usize;
    for i in 0..cnt {
        let (b, _p) = try_read_buf(index, first + i as u32, 2, 0)?;
        unsafe { *bufs.add(i) = b };
        srcs[i] = tmpl.as_mut_ptr();
    }
    let bufs_sl = unsafe { crate::guard::opt_slice(bufs, cnt) };
    try_log_pages(index, bufs_sl, &srcs[..cnt])
}
pub(crate) unsafe fn f1c_write_fl_chain_rs(
    index: *mut sift_abi::HostRel,
    blks: *const u32,
    k: i32,
    ext: *const CSiftFreeExtent,
    n: i32,
    tail: u32,
) -> Result<(), SiftError> {
    let mut imgs = vec![0u8; MAX_GENERIC_XLOG_PAGES * SIFT_BLCKSZ];
    let mut bufs = [INVALID_BUFFER; MAX_GENERIC_XLOG_PAGES];
    let mut pages = [ptr::null_mut::<u8>(); MAX_GENERIC_XLOG_PAGES];
    let mut base = 0usize;
    let ku = k.max(0) as usize;
    let nu = n.max(0) as usize;
    while base < ku {
        let batch = (ku - base).min(MAX_GENERIC_XLOG_PAGES);
        for j in 0..batch {
            let i = base + j;
            let page = unsafe { imgs.as_mut_ptr().add(j * SIFT_BLCKSZ) };
            let first = nu.min(i * SIFT_FREELIST_CAP);
            let cnt = (nu - first).min(SIFT_FREELIST_CAP);
            page_init_img(page, SIFT_PT_FREELIST as u16, 0);
            unsafe {
                let fl = page.add(SIFT_PAGE_DATA_OFFSET);
                let nxt = if i + 1 < ku { *blks.add(i + 1) } else { tail };
                ptr::write_unaligned(fl.cast::<u32>(), nxt);
                ptr::write_unaligned(fl.add(4).cast::<u32>(), cnt as u32);
                if cnt > 0 {
                    sift_pg_base::guard::copy_opt(
                        ext.add(first),
                        fl.add(8).cast::<CSiftFreeExtent>(),
                        cnt,
                    );
                }
            }
            page_set_used(page, fl_used(cnt));
            let blk_i = unsafe { *blks.add(i) };
            let (b, _) = match try_read_buf(index, blk_i, 2, 0) {
                Ok(v) => v,
                Err(e) => {
                    for &ob in &bufs[..j] {
                        unsafe { UnlockReleaseBuffer(ob) };
                    }
                    return Err(e);
                }
            };
            bufs[j] = b;
            pages[j] = page;
        }
        let res = try_log_pages(index, &bufs[..batch], &pages[..batch]);
        for &b in &bufs[..batch] {
            unsafe { UnlockReleaseBuffer(b) };
        }
        res?;
        base += MAX_GENERIC_XLOG_PAGES;
    }
    Ok(())
}
pub(crate) fn f1c_fl_walk_rs(
    index: *mut sift_abi::HostRel,
    metabuf: i32,
    cb: extern "C" fn(*const CFreePageView, *mut c_void) -> bool,
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    try_freelist_walk(index, metabuf, |blk, exts| {
        let v = CFreePageView {
            blk,
            n: exts.len() as u32,
            ext: exts.as_ptr(),
        };
        Ok(cb(&v, ctx))
    })
}
pub(crate) unsafe fn f1c_meta_set_fl_hwm_rs(
    index: *mut sift_abi::HostRel,
    metabuf: i32,
    new_head: u32,
    set_hwm: bool,
    new_hwm: u32,
) -> Result<(), SiftError> {
    try_xlog_edit_one(index, metabuf, 0, |mp| unsafe {
        let m = meta_ptr(mp);
        ptr::write_unaligned(m.add(SIFT_META_OFF_FL_HEAD).cast::<u32>(), new_head);
        if set_hwm {
            ptr::write_unaligned(m.add(SIFT_META_OFF_HWM).cast::<u32>(), new_hwm);
        }
    })
}
pub(crate) unsafe fn f1c_live_rewrite_page_rs(
    index: *mut sift_abi::HostRel,
    blk: u32,
    generation: u64,
    nbytes: u32,
    head_slice: *const u8,
    head_len: usize,
) -> Result<bool, SiftError> {
    let (buf, page) = try_read_buf(index, blk, 0, PG_BUF_EXCL)?;
    let _guard = LockedBuf::new(buf, page);
    let nb = nbytes as usize;
    let mut image = [0u8; SIFT_PAGE_PAYLOAD];
    unsafe {
        sift_pg_base::guard::copy_opt(page.add(SIFT_PAGE_DATA_OFFSET), image.as_mut_ptr(), nb);
        if head_len > 0 && !head_slice.is_null() {
            sift_pg_base::guard::copy_opt(head_slice, image.as_mut_ptr(), head_len);
        }
    }
    let info = buf_page_info(buf);
    let ok = unsafe {
        let op = page.add(SIFT_BLCKSZ - 16);
        let ptype = ptr::read_unaligned(op.cast::<u16>());
        let flags = ptr::read_unaligned(op.add(2).cast::<u16>());
        let part_id = ptr::read_unaligned(op.add(4).cast::<u32>());
        let pgen = ptr::read_unaligned(op.add(8).cast::<u64>());
        let cur = crate::guard::opt_slice(page.add(SIFT_PAGE_DATA_OFFSET), nb);
        info.layout_ok
            && info.used == nbytes
            && u32::from(ptype) == SIFT_PT_LIVE
            && flags == 0
            && part_id == 0
            && pgen == generation
            && cur == &image[..nb]
    };
    if ok {
        return Ok(false);
    }
    try_xlog_edit_one(index, buf, GENERIC_XLOG_FULL_IMAGE as i64, |wp| {
        page_init_img(wp, SIFT_PT_LIVE as u16, generation);
        unsafe { sift_pg_base::guard::copy_opt(image.as_ptr(), wp.add(SIFT_PAGE_DATA_OFFSET), nb) };
        page_set_used(wp, nbytes);
    })?;
    Ok(true)
}
pub(crate) unsafe extern "C" fn f1c_bound_of(
    bounds: *const c_void,
    i: u32,
) -> *const sift_pg_core::sys::root::range::SiftBound {
    unsafe {
        bounds
            .cast::<sift_pg_core::sys::root::range::SiftBound>()
            .add(i as usize)
    }
}
pub(crate) unsafe fn f1c_ref_span_rs(
    index: *mut sift_abi::HostRel,
    refs: &[CSiftChainRef],
    n: u32,
    keys: *const c_void,
) -> Result<(u32, u32), SiftError> {
    let mut bounds = vec![
        <sift_pg_core::sys::root::range::SiftBound as FromZeros>::new_zeroed();
        n.max(1) as usize
    ];
    for (i, r) in refs.iter().enumerate() {
        if !unsafe { sift_bound_unpack(r.lo.as_ptr(), &mut bounds[i]) } {
            let msg = format!("The lower bound of directory reference {i} is no bound.");
            try_raise_store_corrupt(index, &msg)?;
        }
    }
    let shared = unsafe { *keys.cast::<u8>().add(80) != 0 };
    let (mut from, mut to) = (0u32, 0u32);
    unsafe {
        sift_range_span(
            bounds.as_ptr().cast(),
            f1c_bound_of,
            n,
            keys.cast(),
            shared,
            &mut from,
            &mut to,
        )
    };
    Ok((from, to))
}
pub(crate) unsafe fn f1c_write_new_pages_rs(
    index: *mut sift_abi::HostRel,
    blks: *const u32,
    images: *const u8,
    n: i32,
) -> Result<(), SiftError> {
    let mut bufs = [INVALID_BUFFER; MAX_GENERIC_XLOG_PAGES];
    let mut pages = [ptr::null_mut::<u8>(); MAX_GENERIC_XLOG_PAGES];
    let cnt = n.max(0) as usize;
    for i in 0..cnt {
        let (b, _) = match try_read_buf(index, unsafe { *blks.add(i) }, 2, 0) {
            Ok(v) => v,
            Err(e) => {
                for &ob in &bufs[..i] {
                    unsafe { UnlockReleaseBuffer(ob) };
                }
                return Err(e);
            }
        };
        bufs[i] = b;
        pages[i] = unsafe { images.add(i * SIFT_BLCKSZ).cast_mut() };
    }
    let res = try_log_pages(index, &bufs[..cnt], &pages[..cnt]);
    for &b in &bufs[..cnt] {
        unsafe { UnlockReleaseBuffer(b) };
    }
    res
}
pub(crate) fn f1c_err_no_free_below_rs(
    index: *mut sift_abi::HostRel,
    below: u32,
) -> Result<(), SiftError> {
    let rname = rel_name_string(index);
    let msg =
        format!("sift index \"{rname}\" has no free block below block {below} for its directory");
    try_raise_ereport(
        PG_ELEVEL_ERROR,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
        &msg,
        None,
        Some(
            "The pages of the directory move once the blocks released by earlier steps are reusable.",
        ),
    )
}
pub(crate) fn f1c_err_live_corrupt_rs(
    index: *mut sift_abi::HostRel,
    detail: &str,
) -> Result<(), SiftError> {
    let rname = rel_name_string(index);
    let msg = format!("sift index \"{rname}\" is corrupted");
    let hint = "A sift_col index that a VACUUM of pg_sift 4.2.1 to 4.3.5 damaged is restored in place by sift.col_repair; REINDEX rebuilds any index.";
    try_raise_damage_index(index, &msg, Some(detail), Some(hint))
}
pub(crate) fn f1c_err_format_newer_rs(
    index: *mut sift_abi::HostRel,
    major: u16,
    minor: u16,
) -> Result<(), SiftError> {
    let rname = rel_name_string(index);
    let msg = format!(
        "sift index \"{rname}\" uses on-disk format {major}.{minor}, newer than this pg_sift supports (up to {SIFT_FORMAT_MAJOR}.{SIFT_FORMAT_MINOR})"
    );
    let hint = "Upgrade the pg_sift library to the release that wrote this index, on every node that reads it.";
    try_raise_ereport(
        PG_ELEVEL_ERROR,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
        &msg,
        None,
        Some(hint),
    )
}
pub(crate) unsafe fn f1c_dir_has_page_rs(
    index: *mut sift_abi::HostRel,
    generation: u64,
    ptype: u16,
    blk: u32,
) -> Result<bool, SiftError> {
    let snap = dir_read_segs_rs(index)?;
    let mut found = false;
    let segs = unsafe { (*snap).segs_slice() };
    for s in segs {
        if s.generation != generation {
            continue;
        }
        if u32::from(ptype) == SIFT_PT_SEGHEADER as u32 {
            found = s.header_blk == blk;
        } else if s.kind != sift_f1_store::dir_substrate::wire::SiftSegKind::Immutable as u8
            || (u32::from(ptype) != SIFT_PT_DATA as u32 && u32::from(ptype) != SIFT_PT_LIVE)
        {
            found = true;
        } else {
            let (_used, hdr_ptr) = match seg_read_header_used_rs(index, s) {
                Ok(v) => v,
                Err(e) => {
                    unsafe { sift_dir_free(snap) };
                    return Err(e);
                }
            };
            unsafe {
                let live_first = ptr::read_unaligned(hdr_ptr.add(44).cast::<u32>());
                let live_npages = ptr::read_unaligned(hdr_ptr.add(48).cast::<u32>());
                let nextents = ptr::read_unaligned(hdr_ptr.add(128).cast::<u32>()) as usize;
                let exts_bytes = crate::guard::opt_slice(
                    hdr_ptr.add(132).cast::<u8>(),
                    nextents.saturating_mul(size_of::<CSiftExtent>()),
                );
                if u32::from(ptype) == SIFT_PT_LIVE {
                    found = blk >= live_first && blk - live_first < live_npages;
                } else {
                    found = exts_bytes.chunks_exact(8).any(|c| {
                        let start = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                        let nblocks = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
                        blk >= start && blk - start < nblocks
                    });
                }
                sift_host_free(hdr_ptr);
            }
        }
        if found {
            break;
        }
    }
    unsafe { sift_dir_free(snap) };
    Ok(found)
}
pub(crate) fn dir_read_segs_rs(
    index: *mut sift_abi::HostRel,
) -> Result<*mut CSiftDirSnapshot, SiftError> {
    let b = LockedBuf::new(
        try_lock_dir_alone(index, PG_BUF_SHARE as i32)?,
        ptr::null_mut(),
    );
    let d = unsafe { dir_ptr(buf_page_info(b.buf).page) };
    if unsafe { dir_is_chained(d) } {
        drop(b);
        return try_dir_read(index, false, ptr::null());
    }
    let ver = unsafe { ptr::read_unaligned(d.cast::<u32>()) };
    let nsegs = i32::from(unsafe { ptr::read_unaligned(d.add(4).cast::<u16>()) });
    let sz = size_of::<CSiftDirSnapshot>() + nsegs as usize * size_of::<CSiftSegEntry>();
    let raw = unsafe { crate::common::pg_alloc_aligned(ptr::null_mut(), sz, 8, true)? };
    unsafe {
        let s = &mut *(raw.cast::<CSiftDirSnapshot>());
        s.version = ver;
        s.nsegs = nsegs;
        if nsegs > 0 {
            sift_pg_base::guard::copy_opt(
                d.add(8).cast::<CSiftSegEntry>(),
                s.segs_mut_ptr(),
                nsegs.max(0) as usize,
            );
        }
        Ok(s)
    }
}
pub(crate) unsafe fn f1c_meta_peek_rs(
    index: *mut sift_abi::HostRel,
) -> Result<(u32, u32, bool), SiftError> {
    let nblks = if !rel_info(index).is_partitioned_index {
        try_rel_nblocks(index)?
    } else {
        0
    };
    if nblks <= SIFT_DIRECTORY_BLKNO {
        return Ok((0, 0, false));
    }
    let snap = try_dir_read(index, true, ptr::null())?;
    unsafe {
        let hash = (*snap).meta_u32(SIFT_META_OFF_ANALYZER_HASH);
        let flags = (*snap).meta_u32(SIFT_META_OFF_FLAGS);
        let written = segs_have_layout((*snap).segs_slice());
        sift_dir_free(snap);
        Ok((hash, flags, written))
    }
}
#[repr(C)]
pub(crate) struct F21Arg {
    pub(crate) flag: u32,
    pub(crate) minor: u16,
    pub(crate) changed: bool,
}
pub(crate) unsafe extern "C" fn stamp_f21_cb(m: *mut c_void, arg: *mut c_void) -> bool {
    unsafe {
        let a = &mut *(arg.cast::<F21Arg>());
        let fp = m.byte_add(SIFT_META_OFF_FLAGS).cast::<u32>();
        let mp = m.byte_add(SIFT_META_OFF_MINOR).cast::<u16>();
        let cur_f = ptr::read_unaligned(fp);
        let cur_m = ptr::read_unaligned(mp);
        if (cur_f & a.flag) != 0 && cur_m >= a.minor {
            a.changed = false;
            return false;
        }
        ptr::write_unaligned(fp, cur_f | a.flag);
        if cur_m < a.minor {
            ptr::write_unaligned(mp, a.minor);
        }
        a.changed = true;
        true
    }
}
pub(crate) unsafe fn f1c_meta_upgrade_bm25_f21_rs(
    index: *mut sift_abi::HostRel,
    flag: u32,
    minor: u16,
) -> Result<bool, SiftError> {
    let mut a = F21Arg {
        flag,
        minor,
        changed: false,
    };
    try_meta_update(index, stamp_f21_cb, ptr::from_mut(&mut a).cast())?;
    Ok(a.changed)
}
pub(crate) unsafe extern "C" fn rekey_cb(
    m: *mut sift_abi::handles::SiftMetaPageData,
    _d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let mp = m.cast::<crate::store::types::CSiftF1MetaPage>();
        ptr::write_unaligned(
            &raw mut (*mp).analyzer_hash,
            ptr::read_unaligned(arg.cast::<u32>()),
        );
    }
}
pub(crate) fn f1c_rekey_layout_rs(
    index: *mut sift_abi::HostRel,
    mut hash: u32,
) -> Result<(), SiftError> {
    let chg = CSiftDirChange {
        fn_cb: Some(rekey_cb),
        arg: ptr::from_mut(&mut hash).cast(),
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    try_dir_update(index, &chg)
}
pub(crate) unsafe fn f1c_new_gen_rs(index: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_EXCL as i32)?, ptr::null_mut());
    let mut generation = 0u64;
    try_xlog_edit_one(index, mb.buf, 0, |mp| unsafe {
        let p = meta_ptr(mp).add(SIFT_META_OFF_NEXT_GEN).cast::<u64>();
        let cur = ptr::read_unaligned(p);
        ptr::write_unaligned(p, cur + 1);
        generation = cur;
    })?;
    Ok(generation)
}
/* ---- Direct C-ABI exports (`core/f1/store/{store,int}.h`, `core/f1/freelist/int.h`) ---- */
pub unsafe extern "C" fn lock_meta(index: *mut sift_abi::HostRel, mode: c_int) -> i32 {
    unsafe {
        pg_result_out(index, INVALID_BUFFER, |b| {
            *b = try_lock_meta(index, mode)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_dir_version(index: *mut sift_abi::HostRel) -> u32 {
    unsafe {
        pg_result_out(index, 0u32, |v| {
            let b = LockedBuf::new(
                try_lock_dir_alone(index, PG_BUF_SHARE as i32)?,
                ptr::null_mut(),
            );
            *v = ptr::read_unaligned(dir_ptr(buf_page_info(b.buf).page).cast::<u32>());
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read(index: *mut sift_abi::HostRel) -> *mut CSiftDirSnapshot {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |s| {
            *s = try_dir_read(index, true, ptr::null())?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_range(
    index: *mut sift_abi::HostRel,
    keys: *const sift_abi::handles::SiftKeyRange,
) -> *mut CSiftDirSnapshot {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |s| {
            *s = try_dir_read(index, true, keys.cast())?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_segs(
    index: *mut sift_abi::HostRel,
) -> *mut CSiftDirSnapshot {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |s| {
            *s = dir_read_segs_rs(index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn store_update(
    index: *mut sift_abi::HostRel,
    chg: *const CSiftDirChange,
    publish: bool,
    published: *mut c_void,
) {
    unsafe { pg_result(index, || try_store_update(index, &*chg, publish, published)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_update(
    index: *mut sift_abi::HostRel,
    chg: *const CSiftDirChange,
) {
    unsafe { store_update(index, chg, true, ptr::null_mut()) };
}
