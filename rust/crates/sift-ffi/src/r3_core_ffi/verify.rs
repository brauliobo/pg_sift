//! Rust cutover of `src/core/verify.c`.

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_r3_host_pfree;
pub(crate) use crate::r3_core_ffi::crt::io_meta::{
    sift_r3_host_bms_add, sift_r3_host_bms_next, sift_r3_host_palloc, sift_r3_host_repalloc,
    sift_r3_host_store_removable, sift_r3_host_verify_call_visit, sift_r3_host_verify_dir_free,
    sift_r3_host_verify_dir_read, sift_r3_host_verify_freelist_walk, sift_r3_host_verify_gate19,
    sift_r3_host_verify_hwm, sift_r3_host_verify_page_in_flight,
    sift_r3_host_verify_read_seg_extents, sift_r3_host_verify_read_view,
    sift_r3_host_verify_read_wbuf_lanes, sift_r3_host_verify_rel_nblocks,
    sift_r3_host_verify_release_view, sift_r3_host_verify_snap_info, sift_r3_host_verify_wbuf_next,
};
use core::ffi::{c_char, c_void};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{SiftErrBuf, SiftStatus};
use std::collections::HashSet;

use super::{
    CFullTransactionId, INVALID_BLOCK_NUMBER, MAX_BLOCK_NUMBER, fxid_is_valid, set_err,
    sift_r3_host_check_interrupts,
};
use crate::r3_f1_ws_ffi::scan::check_status;

const SIFT_METAPAGE_BLKNO: u32 = 0;
const FIRST_DATA_BLKNO: u32 = 2;
const SIFT_LANES: usize = 8;
const SIFT_SEG_VALRUN: u8 = 5;
const SIFT_PT_SEGHEADER: u16 = 3;
const SIFT_PT_WBUFDATA: u16 = 7;
const SIFT_PT_DIRROOT: u16 = 10;
const SIFT_PT_DIRLEAF: u16 = 11;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CExtent {
    pub start: u32,
    pub nblocks: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CFreeExtent {
    pub start: u32,
    pub nblocks: u32,
    pub safexid: CFullTransactionId,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSegEntry {
    pub gen_id: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

pub type CExtentVisitFn =
    Option<unsafe extern "C" fn(*mut c_void, *const c_char, u64, u32, u64, bool)>;

struct BlockBitset {
    words: Vec<u64>,
}

impl BlockBitset {
    fn new() -> Self {
        Self { words: Vec::new() }
    }

    #[inline]
    fn contains(&self, b: u32) -> bool {
        let w = (b as usize) >> 6;
        if w >= self.words.len() {
            return false;
        }
        (self.words[w] & (1u64 << (b & 63))) != 0
    }

    #[inline]
    fn insert(&mut self, b: u32) {
        let w = (b as usize) >> 6;
        if w >= self.words.len() {
            self.words.resize(w + 1, 0);
        }
        self.words[w] |= 1u64 << (b & 63);
    }

    fn insert_range(&mut self, start: u32, n: u64) {
        if n == 0 {
            return;
        }
        let end = start as usize + n as usize - 1;
        let end_w = end >> 6;
        if end_w >= self.words.len() {
            self.words.resize(end_w + 1, 0);
        }
        for b in (start as usize)..=end {
            self.words[b >> 6] |= 1u64 << (b & 63);
        }
    }

    fn to_pg_bms(&self, err: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
        let mut bms: *mut c_void = core::ptr::null_mut();
        for (wi, &word) in self.words.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros();
                let b = (wi as u32) * 64 + bit;
                // SAFETY: adds member to PG Bitmapset inside `SIFT_HOST_TRY`.
                check_status(unsafe { sift_r3_host_bms_add(&mut bms, b, err) })?;
                w &= w - 1;
            }
        }
        Ok(bms)
    }
}

struct BlockMap {
    index: *mut c_void,
    hwm: u32,
    set: BlockBitset,
    visit: CExtentVisitFn,
    visit_arg: *mut c_void,
    pending: bool,
    err: *mut SiftErrBuf,
    status: SiftStatus,
}

fn mark(
    m: &mut BlockMap,
    start: u32,
    n: u64,
    what: &str,
    what_c: &[u8],
    gen_id: u64,
) -> SiftStatus {
    // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_check_interrupts(m.err) });
    if n == 0 || u64::from(start) + n > u64::from(m.hwm) {
        let msg = format!(
            "The {what} of generation {gen_id} (blocks {start}+{n}) lies past the high-water mark {}.",
            m.hwm
        );
        // SAFETY: sets corrupt index error.
        return unsafe { set_err(m.err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
    }
    for offset in 0..n {
        let b = start + offset as u32;
        if m.set.contains(b) {
            let msg = if gen_id == 0 {
                format!("Block {b} is referenced twice ({what}).")
            } else {
                format!("Block {b} is referenced twice ({what} of generation {gen_id}).")
            };
            // SAFETY: sets corrupt index error.
            return unsafe { set_err(m.err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
        }
    }
    m.set.insert_range(start, n);
    if let Some(vfn) = m.visit {
        // SAFETY: invokes visitor inside `SIFT_HOST_TRY`.
        st_try!(unsafe {
            sift_r3_host_verify_call_visit(
                Some(vfn),
                m.visit_arg,
                what_c.as_ptr().cast::<c_char>(),
                gen_id,
                start,
                n,
                m.pending,
                m.err,
            )
        });
    }
    SiftStatus::Ok
}

unsafe extern "C" fn mark_freelist_cb(
    blk: u32,
    exts: *const CFreeExtent,
    n: u32,
    arg: *mut c_void,
) -> bool {
    // SAFETY: `arg` points to our `BlockMap`.
    let m = unsafe { &mut *arg.cast::<BlockMap>() };
    let st = mark(m, blk, 1, "free list page", b"free list page\0", 0);
    if st != SiftStatus::Ok {
        m.status = st;
        return false;
    }
    for i in 0..(n as usize) {
        // SAFETY: `exts` has `n` valid entries.
        let fe = unsafe { *exts.add(i) };
        let mut pending = false;
        if fxid_is_valid(fe.safexid.value) {
            let mut rem = false;
            // SAFETY: checks removability inside `SIFT_HOST_TRY`.
            let st_r =
                unsafe { sift_r3_host_store_removable(m.index, fe.safexid.value, &mut rem, m.err) };
            if st_r != SiftStatus::Ok {
                m.status = st_r;
                return false;
            }
            pending = !rem;
        }
        m.pending = pending;
        let st = mark(
            m,
            fe.start,
            u64::from(fe.nblocks),
            "free extent",
            b"free extent\0",
            0,
        );
        if st != SiftStatus::Ok {
            m.status = st;
            m.pending = false;
            return false;
        }
    }
    m.pending = false;
    true
}

fn mark_immutable(m: &mut BlockMap, s: &CSegEntry) -> SiftStatus {
    st_try!(mark(
        m,
        s.header_blk,
        1,
        "segment header",
        b"segment header\0",
        s.gen_id,
    ));
    let mut ext: *mut CExtent = core::ptr::null_mut();
    let mut n = 0u32;
    let mut live_first = 0u32;
    let mut live_npages = 0u32;
    // SAFETY: reads segment header page extents inside `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_r3_host_verify_read_seg_extents(
            m.index,
            s,
            &mut ext,
            &mut n,
            &mut live_first,
            &mut live_npages,
            m.err,
        )
    });
    let mut res = SiftStatus::Ok;
    for i in 0..(n as usize) {
        // SAFETY: `ext` has `n` valid entries.
        let e = unsafe { *ext.add(i) };
        res = mark(
            m,
            e.start,
            u64::from(e.nblocks),
            "segment extent",
            b"segment extent\0",
            s.gen_id,
        );
        if res != SiftStatus::Ok {
            break;
        }
    }
    if res == SiftStatus::Ok && live_npages > 0 {
        res = mark(
            m,
            live_first,
            u64::from(live_npages),
            "liveness run",
            b"liveness run\0",
            s.gen_id,
        );
    }
    if !ext.is_null() {
        // SAFETY: `ext` was palloc'd by host helper.
        unsafe { sift_r3_host_pfree(ext.cast::<c_void>()) };
    }
    res
}

fn mark_wbuf(m: &mut BlockMap, s: &CSegEntry) -> SiftStatus {
    st_try!(mark(
        m,
        s.header_blk,
        1,
        "write buffer header",
        b"write buffer header\0",
        s.gen_id,
    ));
    let mut heads = [INVALID_BLOCK_NUMBER; SIFT_LANES];
    // SAFETY: reads wbuf header lane heads inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_verify_read_wbuf_lanes(m.index, s, heads.as_mut_ptr(), m.err) });
    for &head in &heads {
        let mut blk = head;
        while blk <= MAX_BLOCK_NUMBER {
            if blk >= m.hwm {
                let mut hwm = 0u32;
                // SAFETY: refreshes high_water from metapage.
                st_try!(unsafe { sift_r3_host_verify_hwm(m.index, &mut hwm, m.err) });
                m.hwm = hwm;
            }
            st_try!(mark(
                m,
                blk,
                1,
                "write buffer page",
                b"write buffer page\0",
                s.gen_id,
            ));
            let mut next = INVALID_BLOCK_NUMBER;
            // SAFETY: reads next lane block inside `SIFT_HOST_TRY`.
            st_try!(unsafe {
                sift_r3_host_verify_wbuf_next(m.index, blk, s.gen_id, &mut next, m.err)
            });
            blk = next;
        }
    }
    SiftStatus::Ok
}

fn referenced_blocks(
    index: *mut c_void,
    snap: *const c_void,
    visit: CExtentVisitFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<BlockBitset, SiftStatus> {
    let mut hwm = 0u32;
    // SAFETY: reads high_water from metapage.
    check_status(unsafe { sift_r3_host_verify_hwm(index, &mut hwm, err) })?;
    // SAFETY: reads snapshot fields.
    let (segs, nsegs, chain, nchain, _ver, _next_gen, _snap_hwm) =
        unsafe { read_verify_snap_info_full(snap.cast_mut()) };

    let mut m = BlockMap {
        index,
        hwm,
        set: BlockBitset::new(),
        visit,
        visit_arg: arg,
        pending: false,
        err,
        status: SiftStatus::Ok,
    };

    for i in 0..(nsegs.max(0) as usize) {
        // SAFETY: checks interrupts + `segs[i]` is valid.
        check_status(unsafe { sift_r3_host_check_interrupts(err) })?;
        // SAFETY: `segs` has `nsegs` valid entries.
        let s = unsafe { *segs.add(i) };
        check_status(if s.kind == SIFT_SEG_IMMUTABLE {
            mark_immutable(&mut m, &s)
        } else {
            mark_wbuf(&mut m, &s)
        })?;
    }

    // Lock metapage, mark metapage+dir+chain, walk freelist under metapage share lock.
    let mut fl_hwm = 0u32;
    // SAFETY: locks metapage, reads hwm, marks blocks via callback? Wait: mark metapage/chain first after refreshing hwm!
    check_status(unsafe { sift_r3_host_verify_hwm(index, &mut fl_hwm, err) })?;
    m.hwm = fl_hwm;
    check_status(mark(
        &mut m,
        SIFT_METAPAGE_BLKNO,
        2,
        "metapage and directory",
        b"metapage and directory\0",
        0,
    ))?;
    for i in 0..(nchain.max(0) as usize) {
        // SAFETY: `chain` has `nchain` valid entries.
        let cblk = unsafe { *chain.add(i) };
        check_status(mark(
            &mut m,
            cblk,
            1,
            "directory chain page",
            b"directory chain page\0",
            0,
        ))?;
    }
    let mut walked_hwm = 0u32;
    // SAFETY: walks freelist pages under shared metapage lock.
    check_status(unsafe {
        sift_r3_host_verify_freelist_walk(
            index,
            &mut walked_hwm,
            mark_freelist_cb,
            (&raw mut m).cast::<c_void>(),
            err,
        )
    })?;
    if m.status != SiftStatus::Ok {
        return Err(m.status);
    }
    Ok(m.set)
}

/// Fallible Rust core of `sift_store_immutable_extents`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_store_immutable_extents(
    index: *mut c_void,
    s: *const CSegEntry,
    out_nextents: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ext: *mut CExtent = core::ptr::null_mut();
    let mut n = 0u32;
    let mut live_first = 0u32;
    let mut live_npages = 0u32;
    // SAFETY: reads segment header extents inside `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_r3_host_verify_read_seg_extents(
            index,
            s,
            &mut ext,
            &mut n,
            &mut live_first,
            &mut live_npages,
            err,
        )
    });
    let mut grown: *mut c_void = core::ptr::null_mut();
    let new_bytes = ((n as usize) + 2) * core::mem::size_of::<CExtent>();
    // SAFETY: grows `ext` array via `repalloc` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_repalloc(ext.cast::<c_void>(), new_bytes, &mut grown, err) });
    let ext = grown.cast::<CExtent>();
    let mut count = n as usize;
    // SAFETY: `grown` has room for `n + 2` entries and `s` is valid.
    unsafe {
        *ext.add(count) = CExtent {
            start: (*s).header_blk,
            nblocks: 1,
        };
        count += 1;
        if live_npages > 0 {
            *ext.add(count) = CExtent {
                start: live_first,
                nblocks: live_npages,
            };
            count += 1;
        }
        *out_nextents = count as i32;
        *out_ext = ext;
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_store_extent_map`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_store_extent_map(
    index: *mut c_void,
    visit: CExtentVisitFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap: *mut c_void = core::ptr::null_mut();
    // SAFETY: acquires maintenance share lock and reads directory snapshot.
    crate::try_status!(unsafe { sift_r3_host_verify_read_view(index, &mut snap, err) });
    let res = referenced_blocks(index, snap, visit, arg, err);
    // SAFETY: always releases snapshot and maintenance lock.
    unsafe { sift_r3_host_verify_release_view(index, snap) };
    match res {
        Ok(_) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Fallible Rust core of `sift_store_segment_blocks_since`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_store_segment_blocks_since(
    index: *mut c_void,
    snap: *const c_void,
    before: *const c_void,
    out_bms: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hwm = 0u32;
    // SAFETY: reads high_water.
    crate::try_status!(unsafe { sift_r3_host_verify_hwm(index, &mut hwm, err) });
    let (mut b_segs, mut b_n) = (core::ptr::null(), 0i32);
    let (mut s_segs, mut s_n) = (core::ptr::null(), 0i32);
    let (mut c_p, mut c_n, mut ver, mut ng, mut shwm) = (core::ptr::null(), 0i32, 0u32, 0u64, 0u32);
    // SAFETY: reads snapshot arrays.
    unsafe {
        sift_r3_host_verify_snap_info(
            before,
            &mut b_segs,
            &mut b_n,
            &mut c_p,
            &mut c_n,
            &mut ver,
            &mut ng,
            &mut shwm,
        );
        sift_r3_host_verify_snap_info(
            snap,
            &mut s_segs,
            &mut s_n,
            &mut c_p,
            &mut c_n,
            &mut ver,
            &mut ng,
            &mut shwm,
        );
    }
    let mut listed = HashSet::with_capacity(b_n.max(0) as usize);
    for i in 0..(b_n.max(0) as usize) {
        // SAFETY: `b_segs` has `b_n` entries.
        listed.insert(unsafe { (*b_segs.add(i)).gen_id });
    }
    let mut m = BlockMap {
        index,
        hwm,
        set: BlockBitset::new(),
        visit: None,
        visit_arg: core::ptr::null_mut(),
        pending: false,
        err,
        status: SiftStatus::Ok,
    };
    for i in 0..(s_n.max(0) as usize) {
        // SAFETY: `s_segs` has `s_n` entries.
        let s = unsafe { *s_segs.add(i) };
        if !listed.contains(&s.gen_id) {
            st_try!(if s.kind == SIFT_SEG_IMMUTABLE {
                mark_immutable(&mut m, &s)
            } else {
                mark_wbuf(&mut m, &s)
            });
        }
    }
    match m.set.to_pg_bms(err) {
        Ok(bms) => {
            // SAFETY: `out_bms` is writable.
            unsafe { *out_bms = bms };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Fallible Rust core of `sift_store_orphans`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_store_orphans(
    index: *mut c_void,
    seen: *mut *mut c_void,
    out_bms: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap: *mut c_void = core::ptr::null_mut();
    // SAFETY: reads directory snapshot.
    crate::try_status!(unsafe { sift_r3_host_verify_dir_read(index, &mut snap, err) });
    let ref_set = match referenced_blocks(index, snap, None, core::ptr::null_mut(), err) {
        Ok(s) => s,
        Err(st) => {
            // SAFETY: frees snapshot on error.
            unsafe { sift_r3_host_verify_dir_free(snap) };
            return st;
        }
    };
    // SAFETY: reads snapshot info.
    let (segs, nsegs, ver, next_gen, hwm) = unsafe { read_verify_snap_info(snap) };
    let mut buffers = HashSet::new();
    for i in 0..(nsegs.max(0) as usize) {
        // SAFETY: `segs` has `nsegs` valid entries.
        let s = unsafe { *segs.add(i) };
        if s.kind != SIFT_SEG_IMMUTABLE {
            buffers.insert(s.gen_id);
        }
    }

    let mut orphans = BlockBitset::new();
    let mut any_orphan = false;
    for b in FIRST_DATA_BLKNO..hwm {
        // SAFETY: checks interrupts.
        let st_i = unsafe { sift_r3_host_check_interrupts(err) };
        if st_i != SiftStatus::Ok {
            // SAFETY: frees snapshot on error.
            unsafe { sift_r3_host_verify_dir_free(snap) };
            return st_i;
        }
        if ref_set.contains(b) {
            continue;
        }
        let (mut ok, mut ptype, mut pgen) = (false, 0u16, 0u64);
        // SAFETY: reads page header inside `SIFT_HOST_TRY`.
        let st_p = unsafe {
            sift_r3_host_verify_page_in_flight(index, b, &mut ok, &mut ptype, &mut pgen, err)
        };
        if st_p != SiftStatus::Ok {
            // SAFETY: frees snapshot on error.
            unsafe { sift_r3_host_verify_dir_free(snap) };
            return st_p;
        }
        let in_flight = if !ok {
            false
        } else if ptype == SIFT_PT_DIRROOT || ptype == SIFT_PT_DIRLEAF {
            pgen > u64::from(ver)
        } else if !(SIFT_PT_SEGHEADER..=SIFT_PT_WBUFDATA).contains(&ptype) {
            false
        } else {
            pgen >= next_gen || buffers.contains(&pgen)
        };
        if !in_flight {
            orphans.insert(b);
            any_orphan = true;
        }
    }

    let bms = match orphans.to_pg_bms(err) {
        Ok(b) => b,
        Err(st) => {
            // SAFETY: frees snapshot on error.
            unsafe { sift_r3_host_verify_dir_free(snap) };
            return st;
        }
    };
    if !seen.is_null() {
        // SAFETY: `seen` is writable.
        unsafe {
            *seen = if any_orphan {
                snap
            } else {
                core::ptr::null_mut()
            }
        };
    }
    if seen.is_null() || !any_orphan {
        // SAFETY: frees unused snapshot.
        unsafe { sift_r3_host_verify_dir_free(snap) };
    }
    // SAFETY: `out_bms` is writable.
    unsafe { *out_bms = bms };
    SiftStatus::Ok
}

unsafe fn read_verify_snap_info_full(
    snap: *mut c_void,
) -> (*const CSegEntry, i32, *const u32, i32, u32, u64, u32) {
    let (mut segs, mut nsegs, mut c_p, mut c_n) =
        (core::ptr::null(), 0i32, core::ptr::null(), 0i32);
    let (mut ver, mut next_gen, mut hwm) = (0u32, 0u64, 0u32);
    // SAFETY: reads snapshot info from valid `snap`.
    unsafe {
        sift_r3_host_verify_snap_info(
            snap,
            &mut segs,
            &mut nsegs,
            &mut c_p,
            &mut c_n,
            &mut ver,
            &mut next_gen,
            &mut hwm,
        );
    }
    (segs, nsegs, c_p, c_n, ver, next_gen, hwm)
}

unsafe fn read_verify_snap_info(snap: *mut c_void) -> (*const CSegEntry, i32, u32, u64, u32) {
    // SAFETY: reads snapshot info from valid `snap`.
    let (segs, nsegs, _, _, ver, next_gen, hwm) = unsafe { read_verify_snap_info_full(snap) };
    (segs, nsegs, ver, next_gen, hwm)
}

/// Fallible Rust core of `sift_store_block_extents`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_store_block_extents(
    set: *const c_void,
    out_n: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut exts: Vec<CExtent> = Vec::new();
    let mut x = -1i32;
    loop {
        // SAFETY: `bms_next_member` is infallible.
        x = unsafe { sift_r3_host_bms_next(set, x) };
        if x < 0 {
            break;
        }
        let blk = x as u32;
        if let Some(last) = exts.last_mut()
            && last.start + last.nblocks == blk
        {
            last.nblocks += 1;
            continue;
        }
        exts.push(CExtent {
            start: blk,
            nblocks: 1,
        });
    }
    let mut raw: *mut c_void = core::ptr::null_mut();
    let bytes = (exts.len() + 1) * core::mem::size_of::<CExtent>();
    // SAFETY: allocates PG return array inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_palloc(bytes, &mut raw, err) });
    let dst = raw.cast::<CExtent>();
    for (i, &e) in exts.iter().enumerate() {
        // SAFETY: `dst` has capacity `exts.len() + 1`.
        unsafe { *dst.add(i) = e };
    }
    // SAFETY: `out_n` and `out_ext` are writable.
    unsafe {
        *out_n = exts.len() as i32;
        *out_ext = dst;
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_store_verify`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_store_verify(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap: *mut c_void = core::ptr::null_mut();
    // SAFETY: acquires maintenance lock and reads directory snapshot.
    crate::try_status!(unsafe { sift_r3_host_verify_read_view(index, &mut snap, err) });
    let res = (|| -> SiftStatus {
        // SAFETY: checks test gate 19 inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_r3_host_verify_gate19(err) });
        let mut nblocks = 0u32;
        // SAFETY: reads `RelationGetNumberOfBlocks`.
        st_try!(unsafe { sift_r3_host_verify_rel_nblocks(index, &mut nblocks, err) });
        // SAFETY: reads snapshot info.
        let (segs, nsegs, _, next_gen, hwm) = unsafe { read_verify_snap_info(snap) };
        if nblocks < hwm {
            let msg = format!("Relation has {nblocks} blocks, below the high-water mark {hwm}.");
            // SAFETY: sets corrupt index error.
            return unsafe { set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
        }
        let mut seen = HashSet::with_capacity(nsegs.max(0) as usize);
        for i in 0..(nsegs.max(0) as usize) {
            // SAFETY: `segs` has `nsegs` valid entries.
            let s = unsafe { *segs.add(i) };
            if s.kind < SIFT_SEG_IMMUTABLE
                || s.kind > SIFT_SEG_VALRUN
                || s.gen_id == 0
                || s.gen_id >= next_gen
            {
                let msg = format!(
                    "Directory entry {i} has kind {} generation {} (next {next_gen}).",
                    s.kind, s.gen_id
                );
                // SAFETY: sets corrupt index error.
                return unsafe { set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
            }
            if !seen.insert(s.gen_id) {
                let msg = format!("Generation {} appears twice in the directory.", s.gen_id);
                // SAFETY: sets corrupt index error.
                return unsafe { set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
            }
        }
        match referenced_blocks(index, snap, None, core::ptr::null_mut(), err) {
            Ok(_) => SiftStatus::Ok,
            Err(st) => st,
        }
    })();
    // SAFETY: always releases snapshot and maintenance lock.
    unsafe { sift_r3_host_verify_release_view(index, snap) };
    res
}
