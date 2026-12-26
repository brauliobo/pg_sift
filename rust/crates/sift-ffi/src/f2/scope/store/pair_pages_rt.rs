//! Pure-Rust paged FileSet pair-map reader/builder & `build_pairs` runtime
//! (split from `pairs_rt.rs`).

use super::pg_host::{
    sift_pg_build_pairs_leads, sift_pg_file_close, sift_pg_file_rw, sift_pg_fileset_init_files,
    sift_pg_fileset_open_files,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_alloc;
use crate::f2::cube::abi::{SiftScopeMemberSpanC, SiftScopePairMapC};
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_key_ordinal, sift_spm_first_multi};
use crate::f2::storage::common::pg_rs_call;

use super::cfg_hooks::sift_rs_f2b_pair_pages_bsearch;
use super::delta_rt::sift_pg_mcxt_of;
use super::hooks_exec2::{sift_rs_f2b_pair_pages_layout, sift_rs_f2b_pair_share_stats};
use super::pairs_probe::{sift_rs_f2b_pair_attach, sift_rs_f2b_pair_share};
#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_debug1;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_invariant_fail, sift_pg_mcxt_create,
};
use super::spool::sift_rs_f2b_spool_next;
use super::v3_rt::{sift_pg_phase_visit_v3, sift_pg_v3_load_pairs};

const F2B_FAN: usize = 128;
const F2B_LVL: usize = 5;
const F2B_PCC: usize = 8;
const F2B_BLK_BYTES: usize = F2B_FAN * size_of::<SiftScopeMemberSpanC>();
const F2B_ORDS_PER_BLK: usize = F2B_BLK_BYTES / size_of::<u32>();

/// Exact C ABI mirror of `SiftPairRef` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPairRef {
    pub files: [u8; 44],
    pub _pad0: [u8; 4],
    pub npairs: u64,
    pub nkeys: u32,
    pub nmembers: u32,
    pub nsingle: u32,
    pub repeat: bool,
    pub has_multi: bool,
    pub from_btree: bool,
    pub packed: bool,
    pub first_multi: i64,
}

/// Exact C ABI mirror of `SiftScopePairProbe` (104 bytes; 120 under `testing`).
#[repr(C)]
pub(crate) struct CPairProbe {
    pub arg: *mut c_void,
    #[cfg(feature = "testing")]
    pub lookups: u64,
    #[cfg(feature = "testing")]
    pub quiet: bool,
    #[cfg(feature = "testing")]
    pub _pad0: [u8; 7],
    pub lower_bound: Option<unsafe extern "C" fn(*mut c_void, i64) -> u32>,
    pub member_at: Option<unsafe extern "C" fn(*mut c_void, u32) -> SiftScopeMemberSpanC>,
    pub key_at: Option<unsafe extern "C" fn(*mut c_void, u32) -> i64>,
    pub ordinal_at: Option<unsafe extern "C" fn(*mut c_void, u64) -> u32>,
    pub close: Option<unsafe extern "C" fn(*mut c_void)>,
    pub _pad1: [u8; 40],
    pub nsingle: u32,
    pub repeat: bool,
    pub has_multi: bool,
    pub _pad2: [u8; 2],
    pub first_multi: i64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct PBlk {
    raw: [u8; F2B_BLK_BYTES],
}

impl Default for PBlk {
    fn default() -> Self {
        Self {
            raw: [0; F2B_BLK_BYTES],
        }
    }
}

#[repr(C)]
struct PCol {
    file: i32,
    _pad: u32,
    block: u64,
    tag: [u64; F2B_PCC],
    data: [PBlk; F2B_PCC],
}

#[repr(C)]
struct PPages {
    probe: CPairProbe,
    sref: CPairRef,
    packed: bool,
    _pad0: [u8; 7],
    skeys: *const i64,
    smem: *const i64,
    soff: *const u64,
    sords: *const u32,
    cb_raw: [u8; 24],
    mem: PCol,
    keys: PCol,
    ords: PCol,
    fences: [PBlk; F2B_LVL],
    last: [u64; F2B_LVL],
    base: [u64; F2B_LVL],
    cnt: [u32; F2B_LVL],
    top: i32,
    #[cfg(feature = "testing")]
    sp: u64,
    #[cfg(feature = "testing")]
    so: u64,
    #[cfg(feature = "testing")]
    srq: u64,
    #[cfg(feature = "testing")]
    srd: u64,
    #[cfg(feature = "testing")]
    nords: u64,
    #[cfg(feature = "testing")]
    reqs: u64,
    #[cfg(feature = "testing")]
    rds: u64,
    #[cfg(feature = "testing")]
    wrs: u64,
    #[cfg(feature = "testing")]
    mp: u32,
}

const _: () = {
    assert!(size_of::<CPairRef>() == 80);
    #[cfg(feature = "testing")]
    assert!(size_of::<CPairProbe>() == 120);
    #[cfg(not(feature = "testing"))]
    assert!(size_of::<CPairProbe>() == 104);
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pair_attach(
    rf: *const CPairRef,
    pg: *const c_void,
) -> SiftScopePairMapC {
    let mut r: SiftScopePairMapC = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_pair_attach(rf.cast(), pg, (&raw mut r).cast(), eb)
        });
    }
    r
}

pub(crate) unsafe fn sift_f2s_pair_share(
    pm: *const SiftScopePairMapC,
    pg: *mut c_void,
) -> CPairRef {
    let mut r: CPairRef = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_pair_share(pm.cast(), pg, (&raw mut r).cast(), eb)
        });
    }
    r
}

unsafe fn pwb(p: &mut PPages, col: &mut PCol, d: &PBlk, err: *mut SiftErrBuf) -> SiftStatus {
    let _ = &p;
    unsafe { sift_pg_phase_visit_v3(5) };
    let rs = unsafe {
        sift_pg_file_rw(
            col.file,
            d.raw.as_ptr().cast_mut().cast(),
            F2B_BLK_BYTES,
            (col.block * (F2B_BLK_BYTES as u64)) as i64,
            true,
            err,
        )
    };
    if rs == SiftStatus::Ok {
        col.block += 1;
        #[cfg(feature = "testing")]
        {
            p.wrs += 1;
        }
    }
    rs
}

unsafe fn prb(
    p: &mut PPages,
    col_file: i32,
    b: u64,
    last: &mut u64,
    dst: &mut PBlk,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = &p;
    unsafe { sift_pg_phase_visit_v3(6) };
    #[cfg(feature = "testing")]
    if !p.probe.quiet {
        p.reqs += 1;
    }
    if *last == b {
        return SiftStatus::Ok;
    }
    let rs = unsafe {
        sift_pg_file_rw(
            col_file,
            dst.raw.as_mut_ptr().cast(),
            F2B_BLK_BYTES,
            (b * (F2B_BLK_BYTES as u64)) as i64,
            false,
            err,
        )
    };
    if rs == SiftStatus::Ok {
        *last = b;
        #[cfg(feature = "testing")]
        if !p.probe.quiet {
            p.rds += 1;
        }
    }
    rs
}

unsafe fn prcb(
    p: *mut PPages,
    col: *mut PCol,
    b: u64,
    err: *mut SiftErrBuf,
) -> Result<*const PBlk, SiftStatus> {
    let s = (b as usize) & (F2B_PCC - 1);
    let file = unsafe { (*col).file };
    let tag_ptr = unsafe { &mut (*col).tag[s] };
    let data_ptr = unsafe { &mut (*col).data[s] };
    let rs = unsafe { prb(&mut *p, file, b, tag_ptr, data_ptr, err) };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(data_ptr as *const PBlk)
    }
}

unsafe fn read_cached_elem<T: Copy>(p: *mut PPages, col: *mut PCol, blk: u64, idx: usize) -> T {
    let mut val: T = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| match prcb(p, col, blk, eb) {
            Ok(b) => {
                val = *(*b).raw.as_ptr().cast::<T>().add(idx);
                SiftStatus::Ok
            }
            Err(st) => st,
        });
    }
    val
}

unsafe fn alloc_ppages_in_cx(
    name: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut PPages), SiftStatus> {
    let parent_cx = unsafe { sift_host_current_mcxt() };
    let mut cx: *mut c_void = ptr::null_mut();
    let rs = unsafe { sift_pg_mcxt_create(parent_cx.cast(), name.as_ptr(), false, &mut cx, err) };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    let p_raw = unsafe {
        sift_host_alloc(
            cx.cast(),
            ptr::null_mut(),
            size_of::<PPages>(),
            0,
            true,
            err,
        )
    };
    if p_raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    Ok((cx, p_raw.cast()))
}

unsafe fn flush_col0(p: &mut PPages, col_off: usize, err: *mut SiftErrBuf) -> SiftStatus {
    let col = match col_off {
        0 => &raw mut p.mem,
        1 => &raw mut p.keys,
        _ => &raw mut p.ords,
    };
    let blk = unsafe { (*col).data[0] };
    unsafe { pwb(p, &mut *col, &blk, err) }
}

unsafe extern "C" fn pmat_cb(a: *mut c_void, pos: u32) -> SiftScopeMemberSpanC {
    let p = a.cast::<PPages>();
    unsafe { sift_pg_phase_visit_v3(7) };
    if unsafe { (*p).packed } {
        let pr = unsafe { &*p };
        return SiftScopeMemberSpanC {
            id: unsafe { *pr.smem.add(pos as usize) },
            first: unsafe { *pr.soff.add(pos as usize) },
            end: unsafe { *pr.soff.add(pos as usize + 1) },
        };
    }
    unsafe {
        read_cached_elem(
            p,
            &raw mut (*p).mem,
            u64::from(pos / (F2B_FAN as u32)),
            (pos as usize) % F2B_FAN,
        )
    }
}

unsafe extern "C" fn pkat_cb(a: *mut c_void, pos: u32) -> i64 {
    let p = a.cast::<PPages>();
    unsafe { sift_pg_phase_visit_v3(8) };
    if unsafe { (*p).packed } {
        return unsafe { *(*p).skeys.add(pos as usize) };
    }
    unsafe {
        read_cached_elem(
            p,
            &raw mut (*p).keys,
            u64::from(pos / (F2B_FAN as u32)),
            (pos as usize) % F2B_FAN,
        )
    }
}

unsafe extern "C" fn poat_cb(a: *mut c_void, pos: u64) -> u32 {
    let p = a.cast::<PPages>();
    unsafe { sift_pg_phase_visit_v3(9) };
    #[cfg(feature = "testing")]
    if !unsafe { (*p).probe.quiet } {
        unsafe { (*p).nords += 1 };
    }
    if unsafe { (*p).packed } {
        return unsafe { *(*p).sords.add(pos as usize) };
    }
    unsafe {
        read_cached_elem(
            p,
            &raw mut (*p).ords,
            pos / (F2B_ORDS_PER_BLK as u64),
            (pos as usize) % F2B_ORDS_PER_BLK,
        )
    }
}

unsafe extern "C" fn plb_cb(a: *mut c_void, m: i64) -> u32 {
    let p = a.cast::<PPages>();
    unsafe { sift_pg_phase_visit_v3(10) };
    let mut res = 0u32;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut f = 0u32;
            #[cfg(feature = "testing")]
            let st_r = (*p).reqs;
            let top = (*p).top;
            for lv in (0..=top).rev() {
                let lvu = lv as usize;
                let hi = (F2B_FAN as u32).min((*p).cnt[lvu] - f);
                let blk_no = (*p).base[lvu] + u64::from(f / (F2B_FAN as u32));
                let pg = if lv > 0 {
                    let file = (*p).mem.file;
                    let mut last_v = (*p).last[lvu];
                    let mut fence = (*p).fences[lvu];
                    let rs = prb(&mut *p, file, blk_no, &mut last_v, &mut fence, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    (*p).last[lvu] = last_v;
                    (*p).fences[lvu] = fence;
                    &raw const (*p).fences[lvu]
                } else {
                    match prcb(p, &raw mut (*p).mem, blk_no, eb) {
                        Ok(b) => b,
                        Err(st) => return st,
                    }
                };
                #[cfg(feature = "testing")]
                if !(*p).probe.quiet {
                    (*p).mp = (*p).mp.max(((*p).reqs - st_r) as u32);
                }
                let mut ids = [0i64; F2B_FAN];
                let sp_arr = (*pg).raw.as_ptr().cast::<SiftScopeMemberSpanC>();
                for k in 0..(hi as usize) {
                    ids[k] = (*sp_arr.add(k)).id;
                }
                f += sift_rs_f2b_pair_pages_bsearch(ids.as_ptr(), hi, m);
                if f == (*p).cnt[lvu] {
                    res = (*p).sref.nmembers;
                    return SiftStatus::Ok;
                }
                if lv > 0 {
                    f *= F2B_FAN as u32;
                }
            }
            res = f;
            SiftStatus::Ok
        });
    }
    res
}

unsafe extern "C" fn pcls_cb(a: *mut c_void) {
    let p = unsafe { &*a.cast::<PPages>() };
    unsafe { sift_pg_phase_visit_v3(12) };
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope pair view close".as_ptr());
    }
    if !p.packed {
        unsafe {
            sift_pg_file_close(p.mem.file);
            sift_pg_file_close(p.keys.file);
            sift_pg_file_close(p.ords.file);
        }
    }
    let cx = unsafe { sift_pg_mcxt_of(a) };
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), &mut eb) };
}

unsafe fn pil(p: &mut PPages) {
    unsafe {
        sift_pg_phase_visit_v3(11);
        sift_rs_f2b_pair_pages_layout(
            p.sref.nmembers,
            F2B_FAN as u32,
            &mut p.top,
            p.cnt.as_mut_ptr(),
            p.base.as_mut_ptr(),
        );
    }
    for l in 1..=(p.top.max(0) as usize).min(F2B_LVL - 1) {
        p.last[l] = u64::MAX;
    }
}

unsafe fn pview(p: *mut PPages) -> SiftScopePairMapC {
    unsafe { sift_pg_phase_visit_v3(13) };
    let pr = unsafe { &mut *p };
    let r = pr.sref;
    pr.probe = CPairProbe {
        arg: p.cast(),
        #[cfg(feature = "testing")]
        lookups: 0,
        #[cfg(feature = "testing")]
        quiet: false,
        #[cfg(feature = "testing")]
        _pad0: [0; 7],
        lower_bound: if pr.packed { None } else { Some(plb_cb) },
        member_at: Some(pmat_cb),
        key_at: Some(pkat_cb),
        ordinal_at: Some(poat_cb),
        close: Some(pcls_cb),
        _pad1: [0; 40],
        nsingle: r.nsingle,
        repeat: r.repeat,
        has_multi: r.has_multi,
        _pad2: [0; 2],
        first_multi: r.first_multi,
    };
    let mut pm: SiftScopePairMapC = unsafe { core::mem::zeroed() };
    pm.probe = (&raw mut pr.probe).cast();
    pm.nmembers = r.nmembers;
    pm.nkeys = r.nkeys;
    pm.npairs = r.npairs;
    pm.from_btree = r.from_btree;
    pm
}

pub(crate) unsafe fn sift_f2b_hook_pair_bytes(pm_ptr: *const c_void) -> usize {
    let pm = unsafe { &*pm_ptr.cast::<SiftScopePairMapC>() };
    if !pm.probe.is_null() {
        return 0;
    }
    (pm.nkeys as usize) * 8
        + (pm.nmembers as usize) * 8
        + (pm.nmembers as usize + 1) * 8
        + (pm.npairs as usize) * 4
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2b_hook_pair_fold_run(pm_ptr: *const c_void, begin: bool) {
    let pm = unsafe { &*pm_ptr.cast::<SiftScopePairMapC>() };
    if pm.probe.is_null() {
        return;
    }
    let probe = unsafe { &*pm.probe.cast::<CPairProbe>() };
    let p = unsafe { &mut *probe.arg.cast::<PPages>() };
    if begin {
        p.sp = p.probe.lookups;
        p.so = p.nords;
        p.srq = p.reqs;
        p.srd = p.rds;
        p.mp = 0;
    } else {
        unsafe { sift_pg_debug1(c"scope pair fold complete".as_ptr()) };
    }
}

pub(crate) unsafe fn sift_f2b_hook_pair_attach_run(
    ref_ptr: *const c_void,
    page: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (_cx, p_ptr) = match unsafe { alloc_ppages_in_cx(c"scope pair reader", err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let p = unsafe { &mut *p_ptr };
    let r = unsafe { *ref_ptr.cast::<CPairRef>() };
    unsafe { sift_pg_phase_visit_v3(14) };
    p.sref = r;
    if r.packed {
        p.packed = true;
        p.skeys = page.cast::<i64>();
        p.smem = unsafe { p.skeys.add(r.nkeys as usize) };
        p.soff = unsafe { p.smem.add(r.nmembers as usize).cast::<u64>() };
        p.sords = unsafe { p.soff.add(r.nmembers as usize + 1).cast::<u32>() };
    } else {
        let rs = unsafe {
            sift_pg_fileset_open_files(
                p.sref.files.as_mut_ptr().cast(),
                &mut p.mem.file,
                &mut p.keys.file,
                &mut p.ords.file,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        p.mem.block = u64::MAX;
        p.keys.block = u64::MAX;
        p.ords.block = u64::MAX;
        p.mem.tag.fill(u64::MAX);
        p.keys.tag.fill(u64::MAX);
        p.ords.tag.fill(u64::MAX);
        unsafe { pil(p) };
    }
    unsafe { ptr::write(out.cast::<SiftScopePairMapC>(), pview(p)) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_pair_share_run(
    pm_ptr: *const c_void,
    page: *mut c_void,
    out: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_v3(15) };
    let pm = unsafe { &*pm_ptr.cast::<SiftScopePairMapC>() };
    let mut sref: CPairRef = if !pm.probe.is_null() {
        let arg = unsafe { (*pm.probe.cast::<CPairProbe>()).arg };
        unsafe { (*arg.cast::<PPages>()).sref }
    } else {
        let ks = page.cast::<i64>();
        let ms = unsafe { ks.add(pm.nkeys as usize) };
        let of = unsafe { ms.add(pm.nmembers as usize).cast::<u64>() };
        let or = unsafe { of.add(pm.nmembers as usize + 1).cast::<u32>() };
        let mut r: CPairRef = unsafe { core::mem::zeroed() };
        r.nkeys = pm.nkeys;
        r.nmembers = pm.nmembers;
        r.npairs = pm.npairs;
        r.packed = true;
        unsafe {
            if pm.nkeys > 0 {
                ptr::copy_nonoverlapping(pm.scope_keys, ks, pm.nkeys as usize);
            }
            if pm.nmembers > 0 {
                ptr::copy_nonoverlapping(pm.member_ids, ms, pm.nmembers as usize);
            }
            ptr::copy_nonoverlapping(pm.offsets, of, pm.nmembers as usize + 1);
            if pm.npairs > 0 {
                ptr::copy_nonoverlapping(pm.key_ordinals, or, pm.npairs as usize);
            }
            sift_rs_f2b_pair_share_stats(
                pm.offsets,
                pm.nmembers,
                pm.key_ordinals,
                pm.npairs,
                &mut r.nsingle,
                &mut r.repeat,
            );
            r.has_multi = sift_spm_first_multi(pm, &mut r.first_multi);
        }
        r
    };
    sref.from_btree = pm.from_btree;
    unsafe { ptr::write(out.cast::<CPairRef>(), sref) };
    SiftStatus::Ok
}

unsafe fn emit_member_span(
    p: &mut PPages,
    sp: SiftScopeMemberSpanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if p.sref.npairs == 0 {
        return SiftStatus::Ok;
    }
    if sp.end - sp.first == 1 {
        p.sref.nsingle += 1;
    } else if !p.sref.has_multi {
        p.sref.has_multi = true;
        p.sref.first_multi = sp.id;
    }
    let slot = (p.sref.nmembers as usize) % F2B_FAN;
    // SAFETY: `slot < F2B_FAN` fits in `p.mem.data[0].raw`.
    unsafe {
        p.mem.data[0]
            .raw
            .as_mut_ptr()
            .cast::<SiftScopeMemberSpanC>()
            .add(slot)
            .write(sp);
    }
    p.sref.nmembers += 1;
    if (p.sref.nmembers as usize).is_multiple_of(F2B_FAN) {
        let blk = p.mem.data[0];
        let mem_ptr = &raw mut p.mem;
        return unsafe { pwb(p, &mut *mem_ptr, &blk, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_pair_pages_run(
    pairs: *mut c_void,
    keys: *mut c_void,
    multiset: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (cx, p_ptr) = match unsafe { alloc_ppages_in_cx(c"scope pair pages", err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let p = unsafe { &mut *p_ptr };
    unsafe { sift_pg_phase_visit_v3(16) };
    let rs = unsafe {
        sift_pg_fileset_init_files(
            cx,
            p.sref.files.as_mut_ptr().cast(),
            p.cb_raw.as_mut_ptr().cast(),
            &mut p.mem.file,
            &mut p.keys.file,
            &mut p.ords.file,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let pm_raw = unsafe {
        crate::f2::scope::store::common::host_alloc_cur(size_of::<SiftScopePairMapC>(), true, err)
    };
    if pm_raw.is_null() {
        return SiftStatus::ErrOom;
    }
    let pm = pm_raw.cast::<SiftScopePairMapC>();
    unsafe { sift_pg_phase_visit_v3(17) };
    let spool_next_pair = |sp_ptr: *mut c_void| -> Result<Option<(i64, i64)>, SiftStatus> {
        let (mut a, mut b, mut has) = (0i64, 0i64, false);
        let rs = unsafe { sift_rs_f2b_spool_next(sp_ptr.cast(), &mut a, &mut b, &mut has, err) };
        if rs != SiftStatus::Ok {
            Err(rs)
        } else if has {
            Ok(Some((a, b)))
        } else {
            Ok(None)
        }
    };
    let mut prev = 0i64;
    while let Some((key, _id)) = match spool_next_pair(keys) {
        Ok(v) => v,
        Err(st) => return st,
    } {
        if p.sref.nkeys == 0 || prev != key {
            let slot = (p.sref.nkeys as usize) % F2B_FAN;
            unsafe { *p.keys.data[0].raw.as_mut_ptr().cast::<i64>().add(slot) = key };
            p.sref.nkeys += 1;
            if (p.sref.nkeys as usize) % F2B_FAN == 0 {
                let rs = unsafe { flush_col0(p, 1, err) };
                if rs != SiftStatus::Ok {
                    return rs;
                }
            }
        }
        prev = key;
    }
    if (p.sref.nkeys as usize) % F2B_FAN != 0 {
        let rs = unsafe { flush_col0(p, 1, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    p.keys.block = u64::MAX;
    p.keys.tag.fill(u64::MAX);
    unsafe { *pm = pview(p) };
    let mut sp: SiftScopeMemberSpanC = unsafe { core::mem::zeroed() };
    while let Some((id, key)) = match spool_next_pair(pairs) {
        Ok(v) => v,
        Err(st) => return st,
    } {
        if p.sref.npairs == 0 || id != sp.id {
            let rs = unsafe { emit_member_span(p, sp, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            sp = SiftScopeMemberSpanC {
                id,
                first: p.sref.npairs,
                end: p.sref.npairs,
            };
        } else if prev == key {
            if !multiset {
                continue;
            }
            p.sref.repeat = true;
        }
        prev = key;
        let mut ord = -1i32;
        let rs = unsafe { sift_rs_f2a_spm_key_ordinal(pm, key, &mut ord, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if ord < 0 {
            return unsafe {
                sift_pg_invariant_fail(c"scope pair missing from key directory".as_ptr(), err)
            };
        }
        let oslot = (p.sref.npairs as usize) % F2B_ORDS_PER_BLK;
        unsafe { *p.ords.data[0].raw.as_mut_ptr().cast::<u32>().add(oslot) = ord as u32 };
        p.sref.npairs += 1;
        if (p.sref.npairs as usize) % F2B_ORDS_PER_BLK == 0 {
            let rs = unsafe { flush_col0(p, 2, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
        }
        sp.end = p.sref.npairs;
    }
    let rs = unsafe { emit_member_span(p, sp, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe { sift_pg_phase_visit_v3(18) };
    if (p.sref.nmembers as usize) % F2B_FAN != 0 {
        let rs = unsafe { flush_col0(p, 0, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    if (p.sref.npairs as usize) % F2B_ORDS_PER_BLK != 0 {
        let rs = unsafe { flush_col0(p, 2, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    unsafe { pil(p) };
    for lv in 1..=(p.top.max(0) as usize).min(F2B_LVL - 1) {
        let mut ls = u64::MAX;
        let cnt_lv = p.cnt[lv];
        let cnt_prev = p.cnt[lv - 1];
        let base_prev = p.base[lv - 1];
        let mfile = p.mem.file;
        let mut ob = PBlk::default();
        for i in 0..cnt_lv {
            let n = (F2B_FAN as u32).min(cnt_prev - i * (F2B_FAN as u32));
            let mut tmp = PBlk::default();
            let rs = unsafe { prb(p, mfile, base_prev + u64::from(i), &mut ls, &mut tmp, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            let last_id = unsafe {
                (*tmp
                    .raw
                    .as_ptr()
                    .cast::<SiftScopeMemberSpanC>()
                    .add((n - 1) as usize))
                .id
            };
            unsafe {
                (*ob.raw
                    .as_mut_ptr()
                    .cast::<SiftScopeMemberSpanC>()
                    .add((i as usize) % F2B_FAN))
                .id = last_id;
            }
            if ((i + 1) as usize) % F2B_FAN == 0 || i + 1 == cnt_lv {
                let mptr = &raw mut p.mem;
                let rs = unsafe { pwb(p, &mut *mptr, &ob, err) };
                if rs != SiftStatus::Ok {
                    return rs;
                }
            }
        }
        p.fences[lv] = ob;
    }
    p.mem.block = u64::MAX;
    p.ords.block = u64::MAX;
    p.mem.tag.fill(u64::MAX);
    p.ords.tag.fill(u64::MAX);
    unsafe {
        *pm = pview(p);
        *out = pm_raw;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_build_pairs_run(
    heap: *mut c_void,
    ix: *mut c_void,
    sc: *const c_void,
    snap: *mut c_void,
    km: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut leads, mut _rt) = (false, 0.0f64);
    let rs = unsafe { sift_pg_build_pairs_leads(heap, ix, sc, &mut leads, &mut _rt, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut pm: *mut SiftScopePairMapC = ptr::null_mut();
    let rs = unsafe { sift_pg_v3_load_pairs(heap, ix, sc, snap, km, true, &mut pm, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe {
        (*pm).from_btree = leads;
        #[cfg(feature = "testing")]
        sift_pg_debug1(c"scope pair build complete".as_ptr());
        *out = pm.cast();
    }
    SiftStatus::Ok
}
