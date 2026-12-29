use super::hooks_exec2::{sift_rs_f2b_pair_pages_layout, sift_rs_f2b_pair_share_stats};
use super::pairs_probe::{sift_rs_f2b_pair_attach, sift_rs_f2b_pair_share};
#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_debug1;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_invariant_fail, sift_pg_mcxt_create,
};
use super::spool::ScopeSpool;
use super::v3_rt::sift_pg_v3_load_pairs;
use crate::c::sift_host_alloc;
use crate::f2::cube::abi::{SiftScopeMemberSpanC, SiftScopePairMapC};
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_key_ordinal, sift_spm_first_multi};
use crate::scope::store::Phase;
use crate::scope::store::cfg::hooks::sift_rs_f2b_pair_pages_bsearch;
use crate::scope::store::delta::rt::sift_pg_mcxt_of;
use crate::scope::store::pg::{
    sift_pg_build_pairs_leads, sift_pg_file_close, sift_pg_file_rw, sift_pg_fileset_init_files,
    sift_pg_fileset_open_files,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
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
    pub arg: *mut crate::scope::store::structs::CScopeParts,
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
    pub close: Option<unsafe extern "C" fn(*mut crate::scope::store::structs::CScopeParts)>,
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
pub unsafe fn sift_f2s_pair_attach(rf: *const CPairRef, pg: *const c_void) -> SiftScopePairMapC {
    unsafe {
        let mut r = SiftScopePairMapC::default();
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_pair_attach(rf, pg.cast(), &raw mut r))
        });
        r
    }
}
pub(crate) unsafe fn sift_f2s_pair_share(
    pm: *const SiftScopePairMapC,
    pg: *mut c_void,
) -> CPairRef {
    unsafe {
        let mut r: CPairRef = core::mem::zeroed();
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(
                eb,
                sift_rs_f2b_pair_share(pm.cast(), pg.cast(), (&raw mut r).cast()),
            )
        });
        r
    }
}
unsafe fn pwb(p: &mut PPages, col: &mut PCol, d: &PBlk) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let _ = &p;
        Phase::WriteBlock.visit();
        let rs = unsafe {
            crate::status_of(
                err,
                sift_pg_file_rw(
                    col.file,
                    d.raw.as_ptr().cast_mut().cast(),
                    F2B_BLK_BYTES,
                    (col.block * (F2B_BLK_BYTES as u64)) as i64,
                    true,
                ),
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
    })
}
unsafe fn prb(
    p: &mut PPages,
    col_file: i32,
    b: u64,
    last: &mut u64,
    dst: &mut PBlk,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let _ = &p;
    Phase::ReadBlock.visit();
    #[cfg(feature = "testing")]
    if !p.probe.quiet {
        p.reqs += 1;
    }
    if *last == b {
        return SiftStatus::Ok;
    }
    let rs = unsafe {
        crate::status_of(
            err,
            sift_pg_file_rw(
                col_file,
                dst.raw.as_mut_ptr().cast(),
                F2B_BLK_BYTES,
                (b * (F2B_BLK_BYTES as u64)) as i64,
                false,
            ),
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
    err: &mut SiftErrBuf,
) -> Result<*const PBlk, SiftStatus> {
    unsafe {
        let s = (b as usize) & (F2B_PCC - 1);
        let file = (*col).file;
        let tag_ptr = &mut (*col).tag[s];
        let data_ptr = &mut (*col).data[s];
        let rs = prb(&mut *p, file, b, tag_ptr, data_ptr, err);
        if rs != SiftStatus::Ok {
            Err(rs)
        } else {
            Ok(data_ptr as *const PBlk)
        }
    }
}
unsafe fn read_cached_elem<T: Copy>(p: *mut PPages, col: *mut PCol, blk: u64, idx: usize) -> T {
    unsafe {
        let mut val: T = core::mem::zeroed();
        pg_global::call(|eb| match prcb(p, col, blk, eb) {
            Ok(b) => {
                val = *(*b).raw.as_ptr().cast::<T>().add(idx);
                SiftStatus::Ok
            }
            Err(st) => st,
        });
        val
    }
}
unsafe fn alloc_ppages_in_cx(
    name: &'static core::ffi::CStr,
    err: &mut SiftErrBuf,
) -> Result<(*mut c_void, *mut PPages), SiftStatus> {
    unsafe {
        let parent_cx = sift_host_current_mcxt();
        let mut cx = ptr::null_mut();
        crate::check_status(sift_pg_mcxt_create(
            parent_cx,
            name.as_ptr(),
            false,
            &mut cx,
            err,
        ))?;
        let p_raw = sift_host_alloc(cx, ptr::null_mut(), size_of::<PPages>(), 0, true, err);
        if p_raw.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        Ok((cx.cast(), p_raw.cast()))
    }
}
unsafe fn flush_col0(p: &mut PPages, col_off: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        let col = match col_off {
            0 => &raw mut p.mem,
            1 => &raw mut p.keys,
            _ => &raw mut p.ords,
        };
        let blk = (*col).data[0];
        pwb(p, &mut *col, &blk)
    }
}
unsafe extern "C" fn pmat_cb(a: *mut c_void, pos: u32) -> SiftScopeMemberSpanC {
    unsafe {
        let p = a.cast::<PPages>();
        Phase::MemberAt.visit();
        if (*p).packed {
            let pr = &*p;
            return SiftScopeMemberSpanC {
                id: *pr.smem.add(pos as usize),
                first: *pr.soff.add(pos as usize),
                end: *pr.soff.add(pos as usize + 1),
            };
        }
        read_cached_elem(
            p,
            &raw mut (*p).mem,
            u64::from(pos / (F2B_FAN as u32)),
            (pos as usize) % F2B_FAN,
        )
    }
}
unsafe extern "C" fn pkat_cb(a: *mut c_void, pos: u32) -> i64 {
    unsafe {
        let p = a.cast::<PPages>();
        Phase::KeyAt.visit();
        if (*p).packed {
            return *(*p).skeys.add(pos as usize);
        }
        read_cached_elem(
            p,
            &raw mut (*p).keys,
            u64::from(pos / (F2B_FAN as u32)),
            (pos as usize) % F2B_FAN,
        )
    }
}
unsafe extern "C" fn poat_cb(a: *mut c_void, pos: u64) -> u32 {
    unsafe {
        let p = a.cast::<PPages>();
        Phase::OrdinalAt.visit();
        #[cfg(feature = "testing")]
        if !((*p).probe.quiet) {
            (*p).nords += 1;
        }
        if (*p).packed {
            return *(*p).sords.add(pos as usize);
        }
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
    Phase::LowerBound.visit();
    let mut res = 0u32;
    unsafe {
        pg_global::call(|eb| {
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
                    crate::try_status!(prb(&mut *p, file, blk_no, &mut last_v, &mut fence, eb));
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
                f += sift_rs_f2b_pair_pages_bsearch(&ids[..hi as usize], m);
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
unsafe extern "C" fn pcls_cb(a: *mut crate::scope::store::structs::CScopeParts) {
    unsafe {
        let p = &*a.cast::<PPages>();
        Phase::ClosePages.visit();
        #[cfg(feature = "testing")]
        sift_pg_debug1(c"scope pair view close".as_ptr());
        if !p.packed {
            sift_pg_file_close(p.mem.file);
            sift_pg_file_close(p.keys.file);
            sift_pg_file_close(p.ords.file);
        }
        let cx = sift_pg_mcxt_of(a);
        let mut eb = SiftErrBuf::default();
        let _ = sift_host_pg_mcxt_delete(cx, &mut eb);
    }
}
fn pil(p: &mut PPages) {
    unsafe {
        Phase::IndexLayout.visit();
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
    unsafe {
        Phase::View.visit();
        let pr = &mut *p;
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
        let mut pm = SiftScopePairMapC::default();
        pm.probe = (&raw mut pr.probe).cast();
        pm.nmembers = r.nmembers;
        pm.nkeys = r.nkeys;
        pm.npairs = r.npairs;
        pm.from_btree = r.from_btree;
        pm
    }
}
pub(crate) unsafe fn sift_f2b_hook_pair_bytes(pm_ptr: *const SiftScopePairMapC) -> usize {
    let pm = unsafe { &*pm_ptr };
    if !pm.probe.is_null() {
        return 0;
    }
    (pm.nkeys as usize) * 8
        + (pm.nmembers as usize) * 8
        + (pm.nmembers as usize + 1) * 8
        + (pm.npairs as usize) * 4
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2b_hook_pair_fold_run(pm_ptr: *const SiftScopePairMapC, begin: bool) {
    unsafe {
        let pm = &*pm_ptr;
        if pm.probe.is_null() {
            return;
        }
        let probe = &*pm.probe.cast::<CPairProbe>();
        let p = &mut *probe.arg.cast::<PPages>();
        if begin {
            p.sp = p.probe.lookups;
            p.so = p.nords;
            p.srq = p.reqs;
            p.srd = p.rds;
            p.mp = 0;
        } else {
            let bytes = super::pg_leaf::sift_pg_mcxt_allocated(sift_pg_mcxt_of(probe.arg))
                + size_of::<SiftScopePairMapC>() as u64;
            super::pg_leaf::debug1_str(&format!(
                "scope pair fold: pid={} lookups={} ordinals={} requests={} reads={} max_pages={} bytes={bytes}",
                core::ptr::read(&raw const sift_pg_base::pg::externs::MyProcPid),
                p.probe.lookups - p.sp,
                p.nords - p.so,
                p.reqs - p.srq,
                p.rds - p.srd,
                p.mp
            ));
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_pair_attach_run(
    ref_ptr: *const CPairRef,
    page: *const u8,
    out: *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (_cx, p_ptr) = match alloc_ppages_in_cx(c"scope pair reader", err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let (p, r) = (&mut *p_ptr, *ref_ptr);
        Phase::PairAttach.visit();
        p.sref = r;
        if r.packed {
            p.packed = true;
            p.skeys = page.cast::<i64>();
            p.smem = p.skeys.add(r.nkeys as usize);
            p.soff = p.smem.add(r.nmembers as usize).cast::<u64>();
            p.sords = p.soff.add(r.nmembers as usize + 1).cast::<u32>();
        } else {
            crate::try_status!(crate::status_of(
                err,
                sift_pg_fileset_open_files(
                    p.sref.files.as_mut_ptr().cast(),
                    &mut p.mem.file,
                    &mut p.keys.file,
                    &mut p.ords.file
                )
            ));
            p.mem.block = u64::MAX;
            p.keys.block = u64::MAX;
            p.ords.block = u64::MAX;
            p.mem.tag.fill(u64::MAX);
            p.keys.tag.fill(u64::MAX);
            p.ords.tag.fill(u64::MAX);
            pil(p);
        }
        ptr::write(out, pview(p));
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_pair_share_run(
    pm_ptr: *const SiftScopePairMapC,
    page: *mut u8,
    out: *mut CPairRef,
) -> Result<(), sift_host::SiftError> {
    Phase::PairShare.visit();
    let pm = unsafe { &*pm_ptr };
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
                opt_slice(pm.offsets, pm.nmembers as usize + 1),
                opt_slice(pm.key_ordinals, pm.npairs as usize),
                &mut r.nsingle,
                &mut r.repeat,
            );
            r.has_multi = sift_spm_first_multi(pm, &mut r.first_multi);
        }
        r
    };
    sref.from_btree = pm.from_btree;
    unsafe { ptr::write(out, sref) };
    Ok(())
}
unsafe fn emit_member_span(
    p: &mut PPages,
    sp: SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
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
        p.mem.data[0]
            .raw
            .as_mut_ptr()
            .cast::<SiftScopeMemberSpanC>()
            .add(slot)
            .write(sp);
        p.sref.nmembers += 1;
        if (p.sref.nmembers as usize).is_multiple_of(F2B_FAN) {
            let blk = p.mem.data[0];
            let mem_ptr = &raw mut p.mem;
            return crate::status_of(&mut *err, pwb(p, &mut *mem_ptr, &blk));
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_pair_pages_run(
    pairs: *mut c_void,
    keys: *mut c_void,
    multiset: bool,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (cx, p_ptr) = match alloc_ppages_in_cx(c"scope pair pages", &mut *err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let p = &mut *p_ptr;
        Phase::NewPages.visit();
        crate::try_status!(crate::status_of(
            &mut *err,
            sift_pg_fileset_init_files(
                cx.cast(),
                p.sref.files.as_mut_ptr().cast(),
                p.cb_raw.as_mut_ptr().cast(),
                &mut p.mem.file,
                &mut p.keys.file,
                &mut p.ords.file
            )
        ));
        let pm_raw = crate::f2::scope::store::common::host_alloc_cur(
            size_of::<SiftScopePairMapC>(),
            true,
            err,
        );
        if pm_raw.is_null() {
            return SiftStatus::ErrOom;
        }
        let pm = pm_raw.cast::<SiftScopePairMapC>();
        Phase::PairPages.visit();
        let spool_next_pair = |sp_ptr: *mut c_void| {
            (*sp_ptr.cast::<ScopeSpool>())
                .next_pair()
                .map_err(|e| crate::guard::write_error(err, &e))
        };
        let mut prev = 0i64;
        while let Some((key, _id)) = match spool_next_pair(keys) {
            Ok(v) => v,
            Err(st) => return st,
        } {
            if p.sref.nkeys == 0 || prev != key {
                let slot = (p.sref.nkeys as usize) % F2B_FAN;
                *p.keys.data[0].raw.as_mut_ptr().cast::<i64>().add(slot) = key;
                p.sref.nkeys += 1;
                if (p.sref.nkeys as usize) % F2B_FAN == 0 {
                    crate::try_status!(crate::status_of(err, flush_col0(p, 1)));
                }
            }
            prev = key;
        }
        if (p.sref.nkeys as usize) % F2B_FAN != 0 {
            crate::try_status!(crate::status_of(err, flush_col0(p, 1)));
        }
        p.keys.block = u64::MAX;
        p.keys.tag.fill(u64::MAX);
        *pm = pview(p);
        let mut sp = SiftScopeMemberSpanC::default();
        while let Some((id, key)) = match spool_next_pair(pairs) {
            Ok(v) => v,
            Err(st) => return st,
        } {
            if p.sref.npairs == 0 || id != sp.id {
                crate::try_status!(crate::status_of(err, emit_member_span(p, sp)));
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
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_spm_key_ordinal(&*pm, key, &mut ord)
            ));
            if ord < 0 {
                return crate::status_of(
                    &mut *err,
                    sift_pg_invariant_fail(c"scope pair missing from key directory".as_ptr()),
                );
            }
            let oslot = (p.sref.npairs as usize) % F2B_ORDS_PER_BLK;
            *p.ords.data[0].raw.as_mut_ptr().cast::<u32>().add(oslot) = ord as u32;
            p.sref.npairs += 1;
            if (p.sref.npairs as usize) % F2B_ORDS_PER_BLK == 0 {
                crate::try_status!(crate::status_of(err, flush_col0(p, 2)));
            }
            sp.end = p.sref.npairs;
        }
        crate::try_status!(crate::status_of(err, emit_member_span(p, sp)));
        Phase::FinishPages.visit();
        if (p.sref.nmembers as usize) % F2B_FAN != 0 {
            crate::try_status!(crate::status_of(err, flush_col0(p, 0)));
        }
        if (p.sref.npairs as usize) % F2B_ORDS_PER_BLK != 0 {
            crate::try_status!(crate::status_of(err, flush_col0(p, 2)));
        }
        pil(p);
        for lv in 1..=(p.top.max(0) as usize).min(F2B_LVL - 1) {
            let mut ls = u64::MAX;
            let cnt_lv = p.cnt[lv];
            let cnt_prev = p.cnt[lv - 1];
            let base_prev = p.base[lv - 1];
            let (mfile, mut ob) = (p.mem.file, PBlk::default());
            for i in 0..cnt_lv {
                let n = (F2B_FAN as u32).min(cnt_prev - i * (F2B_FAN as u32));
                let mut tmp = PBlk::default();
                crate::try_status!(prb(
                    p,
                    mfile,
                    base_prev + u64::from(i),
                    &mut ls,
                    &mut tmp,
                    &mut *err
                ));
                let last_id = (*tmp
                    .raw
                    .as_ptr()
                    .cast::<SiftScopeMemberSpanC>()
                    .add((n - 1) as usize))
                .id;
                (*ob.raw
                    .as_mut_ptr()
                    .cast::<SiftScopeMemberSpanC>()
                    .add((i as usize) % F2B_FAN))
                .id = last_id;
                if ((i + 1) as usize) % F2B_FAN == 0 || i + 1 == cnt_lv {
                    let mptr = &raw mut p.mem;
                    crate::try_status!(crate::status_of(&mut *err, pwb(p, &mut *mptr, &ob)));
                }
            }
            p.fences[lv] = ob;
        }
        p.mem.block = u64::MAX;
        p.ords.block = u64::MAX;
        p.mem.tag.fill(u64::MAX);
        p.ords.tag.fill(u64::MAX);
        *pm = pview(p);
        *out = pm_raw.cast();
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_build_pairs_run(
    heap: *mut HostRel,
    ix: *mut sift_abi::HostRel,
    sc: *const c_void,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        #[cfg(feature = "testing")]
        let io = || {
            use sift_pg_f2_storage::storage::root::tail::prims::{
                CTailIoSnap, sift_f2s3_tail_io_snap,
            };
            let mut snap = CTailIoSnap::default();
            unsafe { sift_f2s3_tail_io_snap(&mut snap) };
            snap
        };
        #[cfg(feature = "testing")]
        let before = io();
        let (mut leads, mut _rt) = (false, 0.0f64);
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_pg_build_pairs_leads(heap, ix.cast(), sc.cast(), &mut leads, &mut _rt),
            )
        });
        let mut pm = ptr::null_mut();
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_pg_v3_load_pairs(heap, ix, sc, snap, km, true, &mut pm),
            )
        });
        unsafe {
            (*pm).from_btree = leads;
            #[cfg(feature = "testing")]
            let after = io();
            #[cfg(feature = "testing")]
            super::pg_leaf::debug1_str(&format!(
                "scope pair build: pid={} probe={} stats={_rt:.0} members={} keys={} rows={} btree={leads} temp_read={} temp_written={}",
                { sift_pg_base::pg::externs::MyProcPid },
                u8::from(!(*pm).probe.is_null()),
                (*pm).nmembers,
                (*pm).nkeys,
                (*pm).npairs,
                after.temp_read - before.temp_read,
                after.temp_written - before.temp_written
            ));
            *out = pm.cast();
        }
        SiftStatus::Ok
    })
}
