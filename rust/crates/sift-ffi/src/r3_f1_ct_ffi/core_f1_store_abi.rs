//! Split companion module for `core_f1_store_ops.rs`.

#[allow(unused_imports)]
use super::core_f1_fl_ops::{
    f1c_apply_free_page, f1c_extend_rs, f1c_lock_meta_rs, f1c_meta_hwm_head, f1c_take_free_rs,
    freelist_walk_rs, store_free_below_rs, store_free_profile_rs, store_free_stats_rs,
    store_removable_rs,
};
#[allow(unused_imports)]
use super::core_f1_store_abi2::sift_dir_free;
#[allow(unused_imports)]
use super::core_f1_store_ops::prelude::*;
#[allow(unused_imports)]
use super::core_f1_store_ops::{
    CSiftDirChange, CSiftDirParts, CSiftDirSnapshot, SIFT_ALLOC_MAX_LOCKED, SIFT_BM25_SEGFMT_MAX,
    SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_WBUFKEY, SIFT_COL_FORMAT_WIDE_ROWS, SIFT_DIR_CHAINED,
    SIFT_DIR_CHAINED_USED, SIFT_FORMAT_MINOR_BASE, SIFT_FORMAT_MINOR_DIRCHAIN,
    SIFT_FORMAT_MINOR_VERS, SIFT_FORMAT_MINOR_WBUFKEY, SIFT_FREELIST_CAP, SIFT_META_BASE_SIZE,
    SIFT_META_FORMAT_SIZE, SIFT_META_OFF_ANALYZER_HASH, SIFT_META_OFF_FL_HEAD, SIFT_META_OFF_FLAGS,
    SIFT_META_OFF_HWM, SIFT_META_OFF_MAGIC, SIFT_META_OFF_MINOR, SIFT_META_OFF_NDOCS,
    SIFT_META_OFF_NEXT_GEN, SIFT_META_OFF_SUM_DL, SIFT_META_SIZE, SIFT_SEG_VERS, copy_meta_into,
    dir_is_chained, dir_ptr, dir_read_rs, dir_reload_rs, dir_used, fl_used, inval_mapping_rs,
    lock_dir_alone_rs, lock_dir_rs, lock_meta_rs, meta_extended, meta_ptr, meta_update_rs,
};
#[allow(unused_imports)]
use super::core_f1_store_upd_ops::{dir_update_rs, store_update_rs};

pub(crate) unsafe fn f1c_init_new_pages_rs(
    index: *mut c_void,
    first: u32,
    n: u32,
    ptype: u16,
    generation: u64,
    bufs: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tmpl = vec![0u8; SIFT_BLCKSZ];
    page_init_img(tmpl.as_mut_ptr(), ptype, generation);
    let mut srcs = [tmpl.as_mut_ptr(); SIFT_ALLOC_MAX_LOCKED];
    let cnt = n as usize;
    for i in 0..cnt {
        let (b, _p) =
            match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(index, first + i as u32, 2, 0, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        unsafe { *bufs.add(i) = b };
        srcs[i] = tmpl.as_mut_ptr();
    }
    log_pages(index, bufs, srcs.as_ptr(), n as i32, err)
}

pub(crate) unsafe fn f1c_write_fl_chain_rs(
    index: *mut c_void,
    blks: *const u32,
    k: i32,
    ext: *const CSiftFreeExtent,
    n: i32,
    tail: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
                    ptr::copy_nonoverlapping(
                        ext.add(first),
                        fl.add(8).cast::<CSiftFreeExtent>(),
                        cnt,
                    );
                }
            }
            page_set_used(page, fl_used(cnt));
            let blk_i = unsafe { *blks.add(i) };
            let (b, _) = match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(index, blk_i, 2, 0, err)
            {
                Ok(v) => v,
                Err(st) => {
                    for &ob in &bufs[..j] {
                        unsafe { UnlockReleaseBuffer(ob) };
                    }
                    return st;
                }
            };
            bufs[j] = b;
            pages[j] = page;
        }
        let st = log_pages(index, bufs.as_ptr(), pages.as_ptr(), batch as i32, err);
        for &b in &bufs[..batch] {
            unsafe { UnlockReleaseBuffer(b) };
        }
        if !st.is_ok() {
            return st;
        }
        base += MAX_GENERIC_XLOG_PAGES;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn f1c_fl_walk_rs(
    index: *mut c_void,
    metabuf: i32,
    cb: extern "C" fn(*const CFreePageView, *mut c_void) -> bool,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    freelist_walk_rs(
        index,
        metabuf,
        |blk, exts, _eb| {
            let v = CFreePageView {
                blk,
                n: exts.len() as u32,
                ext: exts.as_ptr(),
            };
            Ok(cb(&v, ctx))
        },
        err,
    )
}

pub(crate) unsafe fn f1c_meta_set_fl_hwm_rs(
    index: *mut c_void,
    metabuf: i32,
    new_head: u32,
    set_hwm: bool,
    new_hwm: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut xs = CSiftXlog::default();
    let mut mp = ptr::null_mut();
    let mut st = xlog_start(index, &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, metabuf, 0, &mut mp, err);
    }
    if st.is_ok() {
        unsafe {
            let m = meta_ptr(mp);
            ptr::write_unaligned(m.add(SIFT_META_OFF_FL_HEAD).cast::<u32>(), new_head);
            if set_hwm {
                ptr::write_unaligned(m.add(SIFT_META_OFF_HWM).cast::<u32>(), new_hwm);
            }
        }
        st = xlog_finish(&mut xs, err);
    }
    st
}

pub(crate) unsafe fn f1c_live_rewrite_page_rs(
    index: *mut c_void,
    blk: u32,
    generation: u64,
    nbytes: u32,
    head_slice: *const u8,
    head_len: usize,
    written_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (buf, page) =
        match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(index, blk, 0, PG_BUF_EXCL, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
    let nb = nbytes as usize;
    let mut image = [0u8; SIFT_PAGE_PAYLOAD];
    unsafe {
        ptr::copy_nonoverlapping(page.add(SIFT_PAGE_DATA_OFFSET), image.as_mut_ptr(), nb);
        if head_len > 0 && !head_slice.is_null() {
            ptr::copy_nonoverlapping(head_slice, image.as_mut_ptr(), head_len);
        }
    }
    let info = buf_page_info(buf);
    let ok = unsafe {
        let op = page.add(SIFT_BLCKSZ - 16);
        let ptype = ptr::read_unaligned(op.cast::<u16>());
        let flags = ptr::read_unaligned(op.add(2).cast::<u16>());
        let part_id = ptr::read_unaligned(op.add(4).cast::<u32>());
        let pgen = ptr::read_unaligned(op.add(8).cast::<u64>());
        let cur = core::slice::from_raw_parts(page.add(SIFT_PAGE_DATA_OFFSET), nb);
        info.layout_ok
            && info.used == nbytes
            && u32::from(ptype) == SIFT_PT_LIVE
            && flags == 0
            && part_id == 0
            && pgen == generation
            && cur == &image[..nb]
    };
    if ok {
        unsafe {
            *written_out = false;
            UnlockReleaseBuffer(buf);
        }
        return SiftStatus::Ok;
    }
    let mut xs = CSiftXlog::default();
    let mut wp = ptr::null_mut();
    let mut st = xlog_start(index, &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, buf, GENERIC_XLOG_FULL_IMAGE, &mut wp, err);
    }
    if st.is_ok() {
        page_init_img(wp, SIFT_PT_LIVE as u16, generation);
        unsafe { ptr::copy_nonoverlapping(image.as_ptr(), wp.add(SIFT_PAGE_DATA_OFFSET), nb) };
        page_set_used(wp, nbytes);
        st = xlog_finish(&mut xs, err);
    }
    unsafe { UnlockReleaseBuffer(buf) };
    if st.is_ok() {
        unsafe { *written_out = true };
    }
    st
}

pub(super) unsafe extern "C" fn f1c_bound_of(
    bounds: *const c_void,
    i: u32,
) -> *const crate::flip7_core_root::range::SiftBound {
    // SAFETY: `bounds` is a contiguous array of `SiftBound`.
    unsafe {
        bounds
            .cast::<crate::flip7_core_root::range::SiftBound>()
            .add(i as usize)
    }
}

pub(crate) unsafe fn f1c_ref_span_rs(
    index: *mut c_void,
    refs: *const CSiftChainRef,
    n: u32,
    keys: *const c_void,
    from_out: *mut u32,
    to_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut bounds = vec![
        unsafe { core::mem::zeroed::<crate::flip7_core_root::range::SiftBound>() };
        n.max(1) as usize
    ];
    for i in 0..n as usize {
        let r = unsafe { &*refs.add(i) };
        if !unsafe { sift_bound_unpack(r.lo.as_ptr(), &mut bounds[i]) } {
            let msg = format!("The lower bound of directory reference {i} is no bound.");
            return raise_store_corrupt(index, &msg, err);
        }
    }
    // `SiftKeyRange`: `SiftRange keys` at offset 0 (88 bytes), `bool shared` at offset 88.
    // `SiftKeyRange` = `{ SiftRange keys (80 bytes); bool shared (offset 80); }`.
    let shared = unsafe { *keys.cast::<u8>().add(80) != 0 };
    unsafe {
        sift_range_span(
            bounds.as_ptr().cast(),
            f1c_bound_of,
            n,
            keys.cast(),
            shared,
            from_out,
            to_out,
        )
    };
    SiftStatus::Ok
}

pub(crate) unsafe fn f1c_write_new_pages_rs(
    index: *mut c_void,
    blks: *const u32,
    images: *const u8,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut bufs = [INVALID_BUFFER; MAX_GENERIC_XLOG_PAGES];
    let mut pages = [ptr::null_mut::<u8>(); MAX_GENERIC_XLOG_PAGES];
    let cnt = n.max(0) as usize;
    for i in 0..cnt {
        let (b, _) = match crate::r3_f1_ct_ffi::f1_host::read_buf_mode(
            index,
            unsafe { *blks.add(i) },
            2,
            0,
            err,
        ) {
            Ok(v) => v,
            Err(st) => {
                for &ob in &bufs[..i] {
                    unsafe { UnlockReleaseBuffer(ob) };
                }
                return st;
            }
        };
        bufs[i] = b;
        pages[i] = unsafe { images.add(i * SIFT_BLCKSZ).cast_mut() };
    }
    let st = log_pages(index, bufs.as_ptr(), pages.as_ptr(), n, err);
    for &b in &bufs[..cnt] {
        unsafe { UnlockReleaseBuffer(b) };
    }
    st
}

pub(crate) fn f1c_err_no_free_below_rs(
    index: *mut c_void,
    below: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rname = rel_name_string(index);
    let msg =
        format!("sift index \"{rname}\" has no free block below block {below} for its directory");
    raise_ereport(
        PG_ELEVEL_ERROR,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
        &msg,
        None,
        Some(
            "The pages of the directory move once the blocks released by earlier steps are reusable.",
        ),
        err,
    )
}

pub(crate) fn f1c_err_live_corrupt_rs(
    index: *mut c_void,
    detail: &str,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rname = rel_name_string(index);
    let msg = format!("sift index \"{rname}\" is corrupted");
    let hint = "A sift_col index that a VACUUM of pg_sift 4.2.1 to 4.3.5 damaged is restored in place by sift.col_repair; REINDEX rebuilds any index.";
    raise_damage_index(index, &msg, Some(detail), Some(hint), err)
}

pub(crate) fn f1c_err_format_newer_rs(
    index: *mut c_void,
    major: u16,
    minor: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rname = rel_name_string(index);
    let msg = format!(
        "sift index \"{rname}\" uses on-disk format {major}.{minor}, newer than this pg_sift supports (up to {SIFT_FORMAT_MAJOR}.{SIFT_FORMAT_MINOR})"
    );
    let hint = "Upgrade the pg_sift library to the release that wrote this index, on every node that reads it.";
    raise_ereport(
        PG_ELEVEL_ERROR,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
        &msg,
        None,
        Some(hint),
        err,
    )
}

pub(crate) unsafe fn f1c_dir_has_page_rs(
    index: *mut c_void,
    generation: u64,
    ptype: u16,
    blk: u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap = ptr::null_mut();
    crate::r3_core_ffi::st_try!(dir_read_segs_rs(index, &mut snap, err));
    let mut found = false;
    let segs = unsafe { (*snap).segs_slice() };
    for s in segs {
        if s.generation != generation {
            continue;
        }
        if u32::from(ptype) == SIFT_PT_SEGHEADER {
            found = s.header_blk == blk;
        } else if s.kind != sift_f1_store::dir_substrate::wire::SiftSegKind::Immutable as u8
            || (u32::from(ptype) != SIFT_PT_DATA && u32::from(ptype) != SIFT_PT_LIVE)
        {
            found = true;
        } else {
            let mut hdr_ptr = ptr::null_mut();
            let mut used = 0u32;
            let st = seg_read_header_used_rs(index, s, &mut used, &mut hdr_ptr, err);
            if !st.is_ok() {
                unsafe { sift_dir_free(snap) };
                return st;
            }
            unsafe {
                let live_first = ptr::read_unaligned(hdr_ptr.add(44).cast::<u32>());
                let live_npages = ptr::read_unaligned(hdr_ptr.add(48).cast::<u32>());
                let nextents = ptr::read_unaligned(hdr_ptr.add(128).cast::<u32>()) as usize;
                let exts =
                    core::slice::from_raw_parts(hdr_ptr.add(132).cast::<CSiftExtent>(), nextents);
                if u32::from(ptype) == SIFT_PT_LIVE {
                    found = blk >= live_first && blk - live_first < live_npages;
                } else {
                    found = exts
                        .iter()
                        .any(|e| blk >= e.start && blk - e.start < e.nblocks);
                }
                sift_host_free(hdr_ptr.cast());
            }
        }
        if found {
            break;
        }
    }
    unsafe {
        sift_dir_free(snap);
        *found_out = found;
    }
    SiftStatus::Ok
}

pub(super) fn dir_read_segs_rs(
    index: *mut c_void,
    snap_out: &mut *mut CSiftDirSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b = INVALID_BUFFER;
    crate::r3_core_ffi::st_try!(lock_dir_alone_rs(index, PG_BUF_SHARE as i32, &mut b, err));
    let d = unsafe { dir_ptr(buf_page_info(b).page) };
    if unsafe { dir_is_chained(d) } {
        unsafe { UnlockReleaseBuffer(b) };
        return dir_read_rs(index, false, ptr::null(), snap_out, err);
    }
    let ver = unsafe { ptr::read_unaligned(d.cast::<u32>()) };
    let nsegs = unsafe { ptr::read_unaligned(d.add(4).cast::<u16>()) } as c_int;
    let sz = size_of::<CSiftDirSnapshot>() + nsegs as usize * size_of::<CSiftSegEntry>();
    let raw = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 8, true, err) };
    if raw.is_null() {
        unsafe { UnlockReleaseBuffer(b) };
        return SiftStatus::ErrOom;
    }
    unsafe {
        let s = &mut *(raw.cast::<CSiftDirSnapshot>());
        s.version = ver;
        s.nsegs = nsegs;
        if nsegs > 0 {
            ptr::copy_nonoverlapping(
                d.add(8).cast::<CSiftSegEntry>(),
                s.segs_mut_ptr(),
                nsegs as usize,
            );
        }
        UnlockReleaseBuffer(b);
        *snap_out = s;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn f1c_meta_peek_rs(
    index: *mut c_void,
    hash: *mut u32,
    flags: *mut u32,
    written: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nblks = 0u32;
    crate::r3_core_ffi::st_try!(rel_nblocks(index, &mut nblks, err));
    if rel_info(index).is_partitioned_index || nblks <= SIFT_DIRECTORY_BLKNO {
        unsafe { *written = false };
        return SiftStatus::Ok;
    }
    let mut snap = ptr::null_mut();
    crate::r3_core_ffi::st_try!(dir_read_rs(index, true, ptr::null(), &mut snap, err));
    unsafe {
        *hash = (*snap).meta_u32(SIFT_META_OFF_ANALYZER_HASH);
        *flags = (*snap).meta_u32(SIFT_META_OFF_FLAGS);
        *written = segs_have_layout((*snap).segs_slice());
        sift_dir_free(snap);
    }
    SiftStatus::Ok
}

#[repr(C)]
pub(super) struct F21Arg {
    pub(super) flag: u32,
    pub(super) minor: u16,
    pub(super) changed: bool,
}

pub(super) unsafe extern "C" fn stamp_f21_cb(m: *mut c_void, arg: *mut c_void) -> bool {
    unsafe {
        let a = &mut *(arg.cast::<F21Arg>());
        let fp = m.cast::<u8>().add(SIFT_META_OFF_FLAGS).cast::<u32>();
        let mp = m.cast::<u8>().add(SIFT_META_OFF_MINOR).cast::<u16>();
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
    index: *mut c_void,
    flag: u32,
    minor: u16,
    changed: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F21Arg {
        flag,
        minor,
        changed: false,
    };
    let st = meta_update_rs(index, stamp_f21_cb, ptr::from_mut(&mut a).cast(), err);
    if st.is_ok() {
        unsafe { *changed = a.changed };
    }
    st
}

pub(super) unsafe extern "C" fn rekey_cb(
    m: *mut c_void,
    _d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        ptr::write_unaligned(
            m.cast::<u8>()
                .add(SIFT_META_OFF_ANALYZER_HASH)
                .cast::<u32>(),
            *(arg.cast::<u32>()),
        );
    }
}

pub(crate) fn f1c_rekey_layout_rs(
    index: *mut c_void,
    mut hash: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let chg = CSiftDirChange {
        fn_cb: Some(rekey_cb),
        arg: ptr::from_mut(&mut hash).cast(),
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    dir_update_rs(index, &chg, err)
}

pub(crate) unsafe fn f1c_new_gen_rs(
    index: *mut c_void,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mb = INVALID_BUFFER;
    crate::r3_core_ffi::st_try!(lock_meta_rs(index, PG_BUF_EXCL as i32, &mut mb, err));
    let st = crate::r3_f1_ct_ffi::f1_host::xlog_edit_one(index, mb, 0, err, |mp| unsafe {
        let p = meta_ptr(mp).add(SIFT_META_OFF_NEXT_GEN).cast::<u64>();
        let cur = ptr::read_unaligned(p);
        ptr::write_unaligned(p, cur + 1);
        *gen_out = cur;
    });
    unsafe { UnlockReleaseBuffer(mb) };
    st
}

/* ---- Direct C-ABI exports (`core/f1/store/{store,int}.h`, `core/f1/freelist/int.h`) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lock_meta(index: *mut c_void, mode: c_int) -> i32 {
    let mut b = INVALID_BUFFER;
    unsafe { pg_rs_call(index, |eb| lock_meta_rs(index, mode, &mut b, eb)) };
    b
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_version(index: *mut c_void) -> u32 {
    let mut v = 0u32;
    unsafe {
        pg_rs_call(index, |eb| {
            let mut b = INVALID_BUFFER;
            let st = lock_dir_alone_rs(index, PG_BUF_SHARE as i32, &mut b, eb);
            if st.is_ok() {
                v = ptr::read_unaligned(dir_ptr(buf_page_info(b).page).cast::<u32>());
                UnlockReleaseBuffer(b);
            }
            st
        });
    }
    v
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read(index: *mut c_void) -> *mut CSiftDirSnapshot {
    let mut s = ptr::null_mut();
    unsafe {
        pg_rs_call(index, |eb| {
            dir_read_rs(index, true, ptr::null(), &mut s, eb)
        })
    };
    s
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_range(
    index: *mut c_void,
    keys: *const c_void,
) -> *mut CSiftDirSnapshot {
    let mut s = ptr::null_mut();
    unsafe { pg_rs_call(index, |eb| dir_read_rs(index, true, keys, &mut s, eb)) };
    s
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_segs(index: *mut c_void) -> *mut CSiftDirSnapshot {
    let mut s = ptr::null_mut();
    unsafe { pg_rs_call(index, |eb| dir_read_segs_rs(index, &mut s, eb)) };
    s
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn store_update(
    index: *mut c_void,
    chg: *const CSiftDirChange,
    publish: bool,
    published: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            store_update_rs(index, &*chg, publish, published, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_update(index: *mut c_void, chg: *const CSiftDirChange) {
    unsafe { store_update(index, chg, true, ptr::null_mut()) };
}
