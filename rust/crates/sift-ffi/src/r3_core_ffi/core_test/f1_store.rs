//! Format 1 store segment test harness (`sift_test_seg_*`, `sift_test_journal_work`,
//! `sift_test_pjdir_*`, `sift_maint_relocate_test`, `sift_test_open_*`), replacing
//! `src/host_pg/core_test_f1_store_pg.c` and F1 test hooks.

pub(super) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{CStr, c_char, c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use core::sync::atomic::Ordering;
    pub(crate) use std::ffi::CString;

    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::{
        SIFT_FORMAT_MAJOR, SIFT_MAGIC, SiftSegKind,
    };

    pub(crate) use crate::c_host::{sift_host_alloc, sift_host_free};
    pub(crate) use crate::r3_core_ffi::core_test::{
        CtResult, SiftCoreTestArgs, ct_err, ct_err_code, ct_op, fc_bool, fc_i32, fc_i64, fc_oid,
        make_sqlstate, pg_f1_check_int, res_row, sift_core_test_guc_var, sift_mix64, srf_init,
        srf_put, tuple_row,
    };
    pub(crate) use crate::r3_core_ffi::pg_rs_call;
    pub(crate) use crate::r3_core_ffi::verify::{
        sift_rs_r3_store_block_extents, sift_rs_r3_store_orphans,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_lane_ops::{lane_hdr_ptr, lane_read_locked_rs};
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_space_ops::{CSpaceMove, f1s_run_move_step_rs};
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_store_ops::{
        CSiftDirChange, dir_read_rs, dir_update_rs, sift_dir_free, sift_store_space_exclusive,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_f1_tomb_ops::{
        J_PAGES_READ, J_PAGES_SKIPPED, J_RECORDS_READ,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_freelist_ops::{
        sift_rs_f1_alloc_extent, sift_rs_f1_recycle,
    };
    pub(crate) use crate::r3_f1_ct_ffi::core_store::sift_rs_f1_store_new_gen;
    pub(crate) use crate::r3_f1_ct_ffi::core_tomb_runtime::sift_tomb_find_seg;
    pub(crate) use crate::r3_f1_ct_ffi::f1_host::{
        CSiftXlog, PG_ACCESS_EXCLUSIVE_LOCK, PG_ACCESS_SHARE_LOCK, PG_BUF_EXCL, PG_BUF_SHARE,
        PG_ROW_EXCLUSIVE_LOCK, SIFT_DIRECTORY_BLKNO, SIFT_METAPAGE_BLKNO, SIFT_PT_DATA,
        SIFT_PT_SEGHEADER, SiftF1PgArgs, UnlockReleaseBuffer, bms_free, check_page_rs, lock_page,
        page_init_img, page_set_used, pg_op, pg_query, raise_damage_index, read_buf_op,
        rel_name_string, rel_nblocks, unlock_page, xlog_finish, xlog_register, xlog_start,
    };
    pub(crate) use crate::r3_f1_ct_ffi::f1_shims::sift_f1s_imm_extents_try;
    pub(crate) use crate::r3_f1_ct_ffi::{
        CSiftExtent, CSiftSegEntry, SIFT_BLCKSZ, SIFT_MAX_EXTENTS, SIFT_PAGE_DATA_OFFSET,
        SIFT_PAGE_PAYLOAD,
    };
}
#[allow(unused_imports)]
use self::prelude::*;
#[allow(unused_imports)]
pub(super) use super::f1_store_ops::{add_seg_cb, drop_seg_cb, tomb_pjdir_head};
#[allow(unused_imports)]
pub(crate) use super::f1_store_ops::{
    alloc_many_rs, dispatch, seg_drop_rs, seg_write_rs, sift_maint_relocate_test, sweep_rs,
};

pub(super) const MAX_RANDOM_PIECE: usize = 3 * SIFT_PAGE_PAYLOAD;
pub(super) const SIFT_MAINT_LOCK_BLKNO: u32 = 0;
pub(super) const SIFT_WRITE_SHARED: u32 = 1;
pub(super) const SIFT_ALLOC_MAX_LOCKED: usize = 32;
pub(super) const SIFT_TOMB_DIR_LANE: usize = 1;
pub(super) const AHEAD_PIECES: usize = 40;
pub(super) const RELKIND_INDEX: u32 = b'i' as u32;
pub(super) const RELKIND_RELATION: u32 = b'r' as u32;
pub(super) const ERRCODE_WRONG_OBJECT_TYPE: u32 = make_sqlstate(*b"42809");

#[derive(Clone, Default)]
pub(crate) struct TestSegRs {
    pub generation: u64,
    pub header: u32,
    pub size: u64,
    pub payload: u64,
    pub seed: u64,
    pub piece: u32,
    pub align: u32,
    pub extents: Vec<CSiftExtent>,
}

pub(super) struct AheadPieces {
    pub(super) next: usize,
    pub(super) off: [u64; AHEAD_PIECES],
    pub(super) len: [u32; AHEAD_PIECES],
}

pub(crate) fn maint_lock(idx: *mut c_void, excl: bool, err: *mut SiftErrBuf) -> CtResult<()> {
    let st = lock_page(idx, SIFT_MAINT_LOCK_BLKNO, excl, err);
    if st.is_ok() { Ok(()) } else { Err(st) }
}

pub(crate) fn maint_unlock(idx: *mut c_void, excl: bool) {
    unlock_page(idx, SIFT_MAINT_LOCK_BLKNO, excl);
}

fn open_checked(
    relid: u32,
    mode: i64,
    want: Option<&str>,
    allow_table: bool,
    err: *mut SiftErrBuf,
) -> CtResult<*mut c_void> {
    let cw = want.map(|s| CString::new(s).unwrap_or_default());
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 0;
    a.n[1] = relid;
    a.i[0] = mode;
    a.b[0] = true;
    a.p[1] = cw
        .as_ref()
        .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast());
    ct_op(2, &mut a, err)?;
    let ok = a.n[2] == RELKIND_INDEX || (allow_table && a.n[2] == RELKIND_RELATION);
    if !ok {
        let name = rel_name_string(a.p[0]);
        let _ = close_rel(a.p[0], mode, err);
        let msg = if allow_table {
            format!("\"{name}\" is not an index or a table")
        } else {
            format!("\"{name}\" is not an index")
        };
        return Err(ct_err_code(ERRCODE_WRONG_OBJECT_TYPE, &msg, None, err));
    }
    Ok(a.p[0])
}

pub(crate) fn open_index(
    relid: u32,
    mode: i64,
    want: Option<&str>,
    err: *mut SiftErrBuf,
) -> CtResult<*mut c_void> {
    open_checked(relid, mode, want, false, err)
}

pub(crate) fn open_store(relid: u32, mode: i64, err: *mut SiftErrBuf) -> CtResult<*mut c_void> {
    open_checked(relid, mode, None, true, err)
}

pub(crate) fn close_rel(rel: *mut c_void, mode: i64, err: *mut SiftErrBuf) -> CtResult<()> {
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 1;
    a.p[0] = rel;
    a.i[0] = mode;
    ct_op(2, &mut a, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_open_index_am(
    relid: u32,
    mode: c_int,
    want: *const c_char,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    let w = if want.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(want) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match open_index(relid, i64::from(mode), w.as_deref(), eb) {
                Ok(r) => {
                    out = r;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_open_index(relid: u32, mode: c_int) -> *mut c_void {
    unsafe { sift_test_open_index_am(relid, mode, ptr::null()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_open_store(relid: u32, mode: c_int) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match open_store(relid, i64::from(mode), eb) {
                Ok(r) => {
                    out = r;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    out
}

pub(crate) fn sleep_ms_rs(mut ms: i32, err: *mut SiftErrBuf) -> CtResult<()> {
    while ms > 0 {
        pg_f1_check_int(err)?;
        let mut a = SiftCoreTestArgs::default();
        a.n[0] = 25;
        a.i[0] = i64::from(ms.min(10)) * 1000;
        ct_op(2, &mut a, err)?;
        ms -= 10;
    }
    Ok(())
}

pub(super) fn fill_pattern(seed: u64, mut k: u64, dst: &mut [u8]) {
    let mut pos = 0usize;
    while pos < dst.len() {
        let w = sift_mix64(seed.wrapping_mul(0x100_0000_01B3).wrapping_add(k >> 3));
        let wb = w.to_ne_bytes();
        let sh = (k & 7) as usize;
        let n = (8 - sh).min(dst.len() - pos);
        dst[pos..pos + n].copy_from_slice(&wb[sh..sh + n]);
        pos += n;
        k += n as u64;
    }
}

#[inline]
pub(super) fn next_piece(rng: &mut u64, piece: u32, left: u64) -> u32 {
    let r = sift_mix64(*rng);
    *rng = rng.wrapping_add(1);
    let len = if piece > 0 {
        u64::from(piece)
    } else {
        1 + (r >> 8)
            % if (r & 3) == 0 {
                MAX_RANDOM_PIECE as u64
            } else {
                300
            }
    };
    len.min(left) as u32
}

pub(super) fn aligned_pos(mut pos: u64, align: u32) -> u64 {
    loop {
        let inp = (pos % SIFT_PAGE_PAYLOAD as u64) as usize;
        let room = if inp != 0 { SIFT_PAGE_PAYLOAD - inp } else { 0 };
        let pad = (SIFT_PAGE_DATA_OFFSET + inp).wrapping_neg() & (align as usize - 1);
        if room == 0 || pad < room {
            return pos + pad as u64;
        }
        pos += room as u64;
    }
}

pub(crate) fn write_test_segment_rs(
    wt: *mut c_void,
    generation: u64,
    payload: u64,
    seed: u64,
    piece: u32,
    align: u32,
    entry: &mut CSiftSegEntry,
    err: *mut SiftErrBuf,
) -> CtResult<()> {
    let mut a = SiftCoreTestArgs::default();
    a.n[0] = 4;
    a.p[0] = wt;
    a.u[0] = generation;
    ct_op(2, &mut a, err)?;
    let sw = a.p[1];
    let mut buf = vec![0u8; (piece as usize).max(MAX_RANDOM_PIECE)];
    let mut rng = seed;
    let mut k = 0u64;
    while k < payload {
        let len = next_piece(&mut rng, piece, payload - k);
        if align != 0 {
            let mut ta = SiftCoreTestArgs::default();
            ta.n[0] = 5;
            ta.p[0] = sw;
            ct_op(2, &mut ta, err)?;
            let want = aligned_pos(ta.u[0], align);
            let mut aa = SiftCoreTestArgs::default();
            aa.n[0] = 6;
            aa.p[0] = sw;
            aa.n[1] = align;
            ct_op(2, &mut aa, err)?;
            ct_op(2, &mut ta, err)?;
            if ta.u[0] != want {
                return Err(ct_err(
                    &format!(
                        "alignment to {align} put the stream at {}, expected {want}",
                        ta.u[0]
                    ),
                    err,
                ));
            }
        }
        if seed != 0 {
            fill_pattern(seed, k, &mut buf[..len as usize]);
        }
        let mut wa = SiftCoreTestArgs::default();
        wa.n[0] = 7;
        wa.p[0] = sw;
        wa.p[1] = buf.as_mut_ptr().cast();
        wa.u[0] = u64::from(len);
        ct_op(2, &mut wa, err)?;
        k += u64::from(len);
    }
    let mut fa = SiftCoreTestArgs::default();
    fa.n[0] = 8;
    fa.p[0] = sw;
    ct_op(2, &mut fa, err)?;
    let ext = fa.p[1].cast::<CSiftExtent>();
    let n = fa.i[0].max(0) as usize;
    let mut ta = SiftCoreTestArgs::default();
    ta.n[0] = 5;
    ta.p[0] = sw;
    ct_op(2, &mut ta, err)?;
    let total_bytes = ta.u[0];
    let mut page = vec![0u8; SIFT_BLCKSZ];
    page_init_img(page.as_mut_ptr(), SIFT_PT_SEGHEADER as u16, generation);
    unsafe {
        let h = page.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET);
        ptr::write_unaligned(h.cast::<u64>(), generation);
        ptr::write_unaligned(h.add(8).cast::<u64>(), payload);
        ptr::write_unaligned(h.add(24).cast::<u64>(), seed);
        // sections[0].len at 64+8=72, sections[1].len at 80+8=88, sections[2].len at 96+8=104
        ptr::write_unaligned(h.add(72).cast::<u64>(), total_bytes);
        ptr::write_unaligned(h.add(88).cast::<u64>(), u64::from(piece));
        ptr::write_unaligned(h.add(104).cast::<u64>(), u64::from(align));
        ptr::write_unaligned(h.add(128).cast::<u32>(), n as u32);
        if n > 0 {
            ptr::copy_nonoverlapping(ext, h.add(132).cast::<CSiftExtent>(), n);
        }
    }
    page_set_used(
        page.as_mut_ptr(),
        (132 + n * size_of::<CSiftExtent>()) as u32,
    );
    let mut pa = SiftCoreTestArgs::default();
    pa.n[0] = 9;
    pa.p[0] = wt;
    pa.p[1] = page.as_mut_ptr().cast();
    ct_op(2, &mut pa, err)?;
    *entry = CSiftSegEntry {
        generation,
        kind: SiftSegKind::Immutable as u8,
        header_blk: pa.n[1],
        bytes: total_bytes,
        ndocs: payload,
        ..CSiftSegEntry::default()
    };
    Ok(())
}

pub(crate) fn find_segment_rs(
    index: *mut c_void,
    generation: u64,
    err: *mut SiftErrBuf,
) -> CtResult<Option<TestSegRs>> {
    let mut snap = ptr::null_mut();
    let st = dir_read_rs(index, true, ptr::null(), &mut snap, err);
    if !st.is_ok() {
        return Err(st);
    }
    let hit = unsafe { (*snap).segs_slice() }
        .iter()
        .copied()
        .find(|s| s.generation == generation);
    unsafe { sift_dir_free(snap) };
    let Some(s) = hit else {
        return Ok(None);
    };
    let (buf, p) =
        crate::r3_f1_ct_ffi::f1_host::read_buf_mode(index, s.header_blk, 0, PG_BUF_SHARE, err)?;
    let st = check_page_rs(index, buf, SIFT_PT_SEGHEADER, generation, err);
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(buf) };
        return Err(st);
    }
    let seg = unsafe {
        let h = p.add(SIFT_PAGE_DATA_OFFSET);
        let nextents =
            (ptr::read_unaligned(h.add(128).cast::<u32>()) as usize).min(SIFT_MAX_EXTENTS);
        let exts = core::slice::from_raw_parts(h.add(132).cast::<CSiftExtent>(), nextents).to_vec();
        TestSegRs {
            generation,
            header: s.header_blk,
            size: ptr::read_unaligned(h.add(72).cast::<u64>()),
            payload: ptr::read_unaligned(h.add(8).cast::<u64>()),
            seed: ptr::read_unaligned(h.add(24).cast::<u64>()),
            piece: ptr::read_unaligned(h.add(88).cast::<u64>()) as u32,
            align: ptr::read_unaligned(h.add(104).cast::<u64>()) as u32,
            extents: exts,
        }
    };
    unsafe { UnlockReleaseBuffer(buf) };
    Ok(Some(seg))
}

pub(super) fn mismatch_err(
    index: *mut c_void,
    seg: &TestSegRs,
    off: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rname = rel_name_string(index);
    let msg = format!(
        "sift test segment {} of \"{rname}\" differs at offset {off}",
        seg.generation
    );
    raise_damage_index(index, &msg, None, None, err)
}

pub(crate) fn ahead_next_cb(arg: *mut c_void, off: *mut u64, len: *mut u64) -> bool {
    let p = unsafe { &mut *(arg.cast::<AheadPieces>()) };
    if p.next == AHEAD_PIECES {
        return false;
    }
    unsafe {
        *off = p.off[p.next];
        *len = u64::from(p.len[p.next]);
    }
    p.next += 1;
    true
}

pub(crate) fn read_segment_rs(
    index: *mut c_void,
    seg: &TestSegRs,
    mode: i32,
    err: *mut SiftErrBuf,
) -> CtResult<u64> {
    let mut sr_buf = [0u8; 256];
    let sr = sr_buf.as_mut_ptr().cast::<c_void>();
    let mut ia = SiftCoreTestArgs::default();
    ia.n[0] = 12;
    ia.p[0] = sr;
    ia.p[1] = index;
    ia.p[2] = seg.extents.as_ptr().cast_mut().cast();
    ia.i[0] = seg.extents.len() as i64;
    ia.u[0] = seg.generation;
    ct_op(2, &mut ia, err)?;

    let sr_get =
        |off: u64, len: usize, scratch: *mut u8, eb: *mut SiftErrBuf| -> CtResult<*const u8> {
            let mut ga = SiftCoreTestArgs::default();
            ga.n[0] = 14;
            ga.p[0] = sr;
            ga.p[1] = scratch.cast();
            ga.u[0] = off;
            ga.u[1] = len as u64;
            ct_op(2, &mut ga, eb)?;
            Ok(ga.p[2].cast())
        };
    let sr_prefetch = |eb: *mut SiftErrBuf| -> CtResult<()> {
        let mut pa = SiftCoreTestArgs::default();
        pa.n[0] = 13;
        pa.p[0] = sr;
        pa.u[0] = 0;
        pa.u[1] = seg.size;
        ct_op(2, &mut pa, eb)
    };

    let res: CtResult<u64> = (|| match mode {
        5 => {
            if seg.size < 32 {
                return Err(ct_err("segment too small", err));
            }
            let mut ba = SiftCoreTestArgs::default();
            ba.n[0] = 26;
            ct_op(2, &mut ba, err)?;
            let start = ba.u[0];
            let mut scr = [0u8; 16];
            for i in 0..1000 {
                let off = if i % 2 != 0 { seg.size - 16 } else { 0 };
                let _ = sr_get(off, 16, scr.as_mut_ptr(), err)?;
            }
            ct_op(2, &mut ba, err)?;
            Ok(ba.u[0] - start)
        }
        0 => {
            let max = (seg.piece as usize).max(MAX_RANDOM_PIECE);
            let mut want = vec![0u8; max];
            let scr =
                unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), max, 64, false, err) }
                    .cast::<u8>();
            if scr.is_null() {
                return Err(SiftStatus::ErrOom);
            }
            sr_prefetch(err)?;
            let mut rng = seg.seed;
            let mut pos = 0u64;
            let mut k = 0u64;
            while k < seg.payload {
                let len = next_piece(&mut rng, seg.piece, seg.payload - k) as usize;
                if seg.align != 0 {
                    let to = aligned_pos(pos, seg.align);
                    while pos < to {
                        let gp = sr_get(pos, 1, scr, err)?;
                        if unsafe { *gp } != 0 {
                            return Err(mismatch_err(index, seg, pos, err));
                        }
                        pos += 1;
                    }
                }
                let got = sr_get(pos, len, scr, err)?;
                if seg.align != 0
                    && got != scr.cast_const()
                    && (got as usize) % (seg.align as usize) != 0
                {
                    return Err(ct_err(
                        &format!(
                            "direct pointer for offset {pos} is not {}-aligned",
                            seg.align
                        ),
                        err,
                    ));
                }
                fill_pattern(seg.seed, k, &mut want[..len]);
                if unsafe { core::slice::from_raw_parts(got, len) } != &want[..len] {
                    return Err(mismatch_err(index, seg, pos, err));
                }
                pos += len as u64;
                k += len as u64;
            }
            if pos != seg.size {
                return Err(ct_err(
                    &format!(
                        "segment {} holds {} bytes, replay ended at {pos}",
                        seg.generation, seg.size
                    ),
                    err,
                ));
            }
            Ok(k)
        }
        1 => {
            if seg.align != 0 {
                return Err(ct_err("random reads need an unaligned segment", err));
            }
            let mut want = vec![0u8; MAX_RANDOM_PIECE];
            let mut scr = vec![0u8; MAX_RANDOM_PIECE];
            let mut rng = seg.seed ^ 0x5eed;
            let mut total = 0u64;
            for _ in 0..2000 {
                if seg.size == 0 {
                    break;
                }
                let off = sift_mix64(rng) % seg.size;
                rng = rng.wrapping_add(1);
                let len = next_piece(&mut rng, 0, seg.size - off) as usize;
                fill_pattern(seg.seed, off, &mut want[..len]);
                let got = sr_get(off, len, scr.as_mut_ptr(), err)?;
                if unsafe { core::slice::from_raw_parts(got, len) } != &want[..len] {
                    return Err(mismatch_err(index, seg, off, err));
                }
                total += len as u64;
            }
            Ok(total)
        }
        4 => {
            if seg.align != 0 {
                return Err(ct_err("reads ahead need an unaligned segment", err));
            }
            if seg.size == 0 {
                return Ok(0);
            }
            let mut want = vec![0u8; MAX_RANDOM_PIECE];
            let mut scr = vec![0u8; MAX_RANDOM_PIECE];
            let mut ap = AheadPieces {
                next: 0,
                off: [0; AHEAD_PIECES],
                len: [0; AHEAD_PIECES],
            };
            let mut rng = seg.seed ^ 0xa4ead;
            for s in &mut ap.off {
                *s = sift_mix64(rng) % seg.size;
                rng = rng.wrapping_add(1);
            }
            ap.off.sort_unstable();
            for i in 0..AHEAD_PIECES {
                ap.len[i] = next_piece(&mut rng, 0, seg.size - ap.off[i]);
            }
            let mut aa = SiftCoreTestArgs::default();
            aa.n[0] = 15;
            aa.p[0] = sr;
            aa.p[1] = ptr::from_mut(&mut ap).cast();
            aa.u[0] = seg.size;
            ct_op(2, &mut aa, err)?;
            let mut ca = SiftCoreTestArgs::default();
            ca.n[0] = 28;
            ca.p[0] = sr;
            ct_op(2, &mut ca, err)?;
            let mut total = 0u64;
            for i in 0..AHEAD_PIECES {
                let len = ap.len[i] as usize;
                fill_pattern(seg.seed, ap.off[i], &mut want[..len]);
                let got = sr_get(ap.off[i], len, scr.as_mut_ptr(), err)?;
                if unsafe { core::slice::from_raw_parts(got, len) } != &want[..len] {
                    return Err(mismatch_err(index, seg, ap.off[i], err));
                }
                total += len as u64;
            }
            Ok(total)
        }
        _ => {
            let chunk = if mode == 2 {
                SIFT_PAGE_PAYLOAD
            } else {
                1024 * 1024
            };
            let mut scr = if chunk > SIFT_PAGE_PAYLOAD {
                vec![0u8; chunk]
            } else {
                Vec::new()
            };
            let scr_ptr = if scr.is_empty() {
                ptr::null_mut()
            } else {
                scr.as_mut_ptr()
            };
            sr_prefetch(err)?;
            let mut sum = 0u64;
            let mut off = 0u64;
            while off < seg.size {
                let len = chunk.min((seg.size - off) as usize);
                let p = sr_get(off, len, scr_ptr, err)?;
                sum = sum.wrapping_add(unsafe { u64::from(*p) + u64::from(*p.add(len - 1)) });
                off += chunk as u64;
            }
            Ok(if sum == 0x1_2345_6789 { 0 } else { seg.size })
        }
    })();
    let mut ra = SiftCoreTestArgs::default();
    ra.n[0] = 16;
    ra.p[0] = sr;
    let _ = ct_op(2, &mut ra, err);
    res
}
