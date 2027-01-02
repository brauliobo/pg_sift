#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_debug1;
use sift_f2_scope_store::hooks_exec2::pair_share_scan_stats;
use sift_host::SiftError;

use super::spool::ScopeSpool;
use super::twohop_rt::load_pairs;
use crate::c::sift_host_alloc;
use crate::f2::cube::abi::{SiftScopeMemberSpanC, SiftScopePairMapC, SiftScopePairProbeC};
use crate::f2::cube::pairmap::sift_spm_first_multi;
use crate::scope::store::Phase;

use crate::scope::store::delta::rt::sift_pg_mcxt_of;
use crate::scope::store::pg::probe::pairs_lead;
use crate::scope::store::pg::{
    sift_pg_file_close, sift_pg_file_rw, sift_pg_fileset_init_files, sift_pg_fileset_open_files,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;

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
sift_pg_base::from_zeros!(CPairRef);
type Members = [SiftScopeMemberSpanC; F2B_FAN];
type Keys = [i64; F2B_BLK_BYTES / size_of::<i64>()];
type Ordinals = [u32; F2B_ORDS_PER_BLK];
trait PairBlock {}
impl PairBlock for Members {}
impl PairBlock for Keys {}
impl PairBlock for Ordinals {}
#[repr(C)]
struct PCol<B: PairBlock> {
    file: i32,
    block: u64,
    tag: [u64; F2B_PCC],
    data: [B; F2B_PCC],
}
#[repr(C)]
struct PairPageReads {
    #[cfg(feature = "testing")]
    requests: u64,
    #[cfg(feature = "testing")]
    misses: u64,
}
#[repr(C)]
struct PPages {
    probe: SiftScopePairProbeC,
    sref: CPairRef,
    packed: bool,
    _pad0: [u8; 7],
    skeys: *const i64,
    smem: *const i64,
    soff: *const u64,
    sords: *const u32,
    mem: PCol<Members>,
    keys: PCol<Keys>,
    ords: PCol<Ordinals>,
    fences: [Members; F2B_LVL],
    reads: PairPageReads,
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
    mp: u32,
}
const _: () = {
    assert!(size_of::<CPairRef>() == 80);
    #[cfg(feature = "testing")]
    assert!(size_of::<SiftScopePairProbeC>() == 120);
    #[cfg(not(feature = "testing"))]
    assert!(size_of::<SiftScopePairProbeC>() == 104);
};
impl PairPageReads {
    fn load<B: PairBlock>(
        &mut self,
        file: i32,
        block: u64,
        last: &mut u64,
        dst: &mut B,
        _probe: &SiftScopePairProbeC,
    ) -> Result<(), SiftError> {
        Phase::ReadBlock.visit();
        #[cfg(feature = "testing")]
        if !_probe.quiet {
            self.requests += 1;
        }
        if *last != block {
            transfer(file, block, dst, false)?;
            *last = block;
            #[cfg(feature = "testing")]
            if !_probe.quiet {
                self.misses += 1;
            }
        }
        Ok(())
    }
}
fn transfer<B: PairBlock>(file: i32, block: u64, page: &mut B, write: bool) -> Result<(), SiftError> {
    const {
        assert!(size_of::<B>() == F2B_BLK_BYTES);
    }
    unsafe {
        sift_pg_file_rw(
            file,
            core::ptr::from_mut(page).cast(),
            F2B_BLK_BYTES,
            (block * F2B_BLK_BYTES as u64) as i64,
            write,
        )
    }
}
impl<B: PairBlock> PCol<B> {
    fn flush(&mut self) -> Result<(), SiftError> {
        Phase::WriteBlock.visit();
        transfer(self.file, self.block, &mut self.data[0], true)?;
        self.block += 1;
        Ok(())
    }
    fn cached(&mut self, b: u64, reads: &mut PairPageReads, probe: &SiftScopePairProbeC) -> Result<&B, SiftError> {
        let slot = b as usize & (F2B_PCC - 1);
        let page = &mut self.data[slot];
        reads.load(self.file, b, &mut self.tag[slot], page, probe)?;
        Ok(page)
    }
    fn start_reading(&mut self) {
        self.block = u64::MAX;
        self.tag.fill(u64::MAX);
    }
}
fn alloc_ppages_in_cx(name: &'static core::ffi::CStr) -> Result<(*mut c_void, *mut PPages), sift_host::SiftError> {
    unsafe {
        let cx = super::common::mcxt_create_child(name, false)?;
        let mut eb = SiftErrBuf::default();
        let p_raw = sift_host_alloc(cx, ptr::null_mut(), size_of::<PPages>(), 0, true, &mut eb);
        if p_raw.is_null() {
            return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        Ok((cx.cast(), p_raw.cast()))
    }
}
impl PPages {
    fn key(&mut self, pos: u64) -> Result<i64, SiftError> {
        Phase::KeyAt.visit();
        Ok(self.keys.cached(pos / F2B_FAN as u64, &mut self.reads, &self.probe)?[pos as usize % F2B_FAN])
    }
    fn lower_bound(&mut self, m: i64) -> Result<u32, SiftError> {
        Phase::LowerBound.visit();
        let mut first = 0;
        #[cfg(feature = "testing")]
        let start = self.reads.requests;
        for lv in (0..=self.top).rev() {
            let i = lv as usize;
            let n = (F2B_FAN as u32).min(self.cnt[i] - first);
            let block = self.base[i] + u64::from(first / F2B_FAN as u32);
            let page = if lv > 0 {
                self.reads.load(self.mem.file, block, &mut self.last[i], &mut self.fences[i], &self.probe)?;
                &self.fences[i]
            } else {
                self.mem.cached(block, &mut self.reads, &self.probe)?
            };
            #[cfg(feature = "testing")]
            if !self.probe.quiet {
                self.mp = self.mp.max((self.reads.requests - start) as u32);
            }
            first += page[..n as usize].partition_point(|span| span.id < m) as u32;
            if first == self.cnt[i] {
                return Ok(self.sref.nmembers);
            }
            if lv > 0 {
                first *= F2B_FAN as u32;
            }
        }
        Ok(first)
    }
}
unsafe extern "C" fn pmat_cb(a: *mut u8, pos: u32) -> SiftScopeMemberSpanC {
    unsafe {
        let p = { &mut *a.cast::<PPages>() };
        Phase::MemberAt.visit();
        let i = pos as usize;
        if p.packed {
            return SiftScopeMemberSpanC { id: *p.smem.add(i), first: *p.soff.add(i), end: *p.soff.add(i + 1) };
        }
        crate::pg_result_val(None, || {
            Ok(p.mem.cached(u64::from(pos / F2B_FAN as u32), &mut p.reads, &p.probe)?[i % F2B_FAN])
        })
    }
}
unsafe extern "C" fn pkat_cb(a: *mut u8, pos: u32) -> i64 {
    unsafe {
        let p = { &mut *a.cast::<PPages>() };
        if p.packed {
            Phase::KeyAt.visit();
            return *p.skeys.add(pos as usize);
        }
        crate::pg_result_val(None, || p.key(u64::from(pos)))
    }
}
unsafe extern "C" fn poat_cb(a: *mut u8, pos: u64) -> u32 {
    unsafe {
        let p = { &mut *a.cast::<PPages>() };
        Phase::OrdinalAt.visit();
        #[cfg(feature = "testing")]
        if !p.probe.quiet {
            p.nords += 1;
        }
        if p.packed {
            return *p.sords.add(pos as usize);
        }
        crate::pg_result_val(None, || {
            Ok(p.ords.cached(pos / F2B_ORDS_PER_BLK as u64, &mut p.reads, &p.probe)?[pos as usize % F2B_ORDS_PER_BLK])
        })
    }
}
unsafe extern "C" fn plb_cb(a: *mut u8, m: i64) -> u32 {
    unsafe { crate::pg_result_val(None, || (*a.cast::<PPages>()).lower_bound(m)) }
}
unsafe extern "C" fn pcls_cb(a: *mut u8) {
    unsafe {
        let p = &*a.cast::<PPages>();
        Phase::ClosePages.visit();
        #[cfg(feature = "testing")]
        sift_pg_debug1(c"scope pair view close");
        if !p.packed {
            sift_pg_file_close(p.mem.file);
            sift_pg_file_close(p.keys.file);
            sift_pg_file_close(p.ords.file);
        }
        let cx = sift_pg_mcxt_of(a.cast());
        sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
    }
}
fn pil(p: &mut PPages) {
    Phase::IndexLayout.visit();
    (p.top, p.cnt, p.base) = sift_f2_scope_store::hooks_exec2::pair_pages_index_layout(p.sref.nmembers, F2B_FAN as u32);
    for l in 1..=(p.top.max(0) as usize).min(F2B_LVL - 1) {
        p.last[l] = u64::MAX;
    }
}
fn pview(pr: &mut PPages) -> SiftScopePairMapC {
    {
        Phase::View.visit();
        let r = pr.sref;
        pr.probe = SiftScopePairProbeC {
            arg: core::ptr::from_mut(pr).cast(),
            #[cfg(feature = "testing")]
            lookups: Default::default(),
            #[cfg(feature = "testing")]
            quiet: false,
            lower_bound: if pr.packed { None } else { Some(plb_cb) },
            member_at: Some(pmat_cb),
            key_at: Some(pkat_cb),
            ordinal_at: Some(poat_cb),
            close: Some(pcls_cb),
            lookup_member: None,
            range_hits: None,
            write_pck2: None,
            materialize: None,
            scan_range: None,
            nsingle: r.nsingle,
            repeat: r.repeat,
            has_multi: r.has_multi,
            lazy_keys: false,
            first_multi: r.first_multi,
        };
        SiftScopePairMapC {
            probe: (&raw mut pr.probe).cast(),
            nmembers: r.nmembers,
            nkeys: r.nkeys,
            npairs: r.npairs,
            from_btree: r.from_btree,
            ..Default::default()
        }
    }
}
pub(crate) fn pair_bytes(pm: &SiftScopePairMapC) -> usize {
    if !pm.probe.is_null() {
        return 0;
    }
    (pm.nkeys as usize) * 8 + (pm.nmembers as usize) * 8 + (pm.nmembers as usize + 1) * 8 + (pm.npairs as usize) * 4
}
#[cfg(feature = "testing")]
pub(crate) fn sift_f2b_hook_pair_fold_run(pm: &SiftScopePairMapC, begin: bool) {
    unsafe {
        let Some(probe) = crate::f2::cube::abi::probe_of(pm) else { return };
        let p = &mut *probe.arg.cast::<PPages>();
        if begin {
            p.sp = p.probe.lookups.get();
            p.so = p.nords;
            p.srq = p.reads.requests;
            p.srd = p.reads.misses;
            p.mp = 0;
        } else {
            let bytes = super::pg_leaf::sift_pg_mcxt_allocated(sift_pg_mcxt_of(probe.arg.cast()))
                + size_of::<SiftScopePairMapC>() as u64;
            super::pg_leaf::debug1_str(&format!(
                "scope pair fold: pid={} lookups={} ordinals={} requests={} reads={} max_pages={} bytes={bytes}",
                core::ptr::read(&raw const sift_pg_base::pg::externs::MyProcPid),
                p.probe.lookups.get() - p.sp,
                p.nords - p.so,
                p.reads.requests - p.srq,
                p.reads.misses - p.srd,
                p.mp
            ));
        }
    }
}
pub(crate) unsafe fn sift_f2s_pair_attach(r: &CPairRef, page: *const u8) -> Result<SiftScopePairMapC, SiftError> {
    unsafe {
        let (_cx, p_ptr) = alloc_ppages_in_cx(c"scope pair reader")?;
        let p = &mut *p_ptr;
        Phase::PairAttach.visit();
        p.sref = *r;
        if r.packed {
            p.packed = true;
            p.skeys = page.cast::<i64>();
            p.smem = p.skeys.add(r.nkeys as usize);
            p.soff = p.smem.add(r.nmembers as usize).cast::<u64>();
            p.sords = p.soff.add(r.nmembers as usize + 1).cast::<u32>();
        } else {
            sift_pg_fileset_open_files(
                &mut *p.sref.files.as_mut_ptr().cast(),
                &mut p.mem.file,
                &mut p.keys.file,
                &mut p.ords.file,
            )?;
            p.mem.start_reading();
            p.keys.start_reading();
            p.ords.start_reading();
            pil(p);
        }
        Ok(pview(&mut *p))
    }
}
pub(crate) unsafe fn sift_f2s_pair_share(pm: &SiftScopePairMapC, page: *mut u8) -> CPairRef {
    unsafe {
        Phase::PairShare.visit();
        let mut sref: CPairRef = if !pm.probe.is_null() {
            let arg = { (*pm.probe.cast::<SiftScopePairProbeC>()).arg };
            (*arg.cast::<PPages>()).sref
        } else {
            let ks = page.cast::<i64>();
            let ms = { ks.add(pm.nkeys as usize) };
            let of = { ms.add(pm.nmembers as usize).cast::<u64>() };
            let or = { of.add(pm.nmembers as usize + 1).cast::<u32>() };
            let mut r: CPairRef = sift_pg_base::zero::FromZeros::new_zeroed();
            r.nkeys = pm.nkeys;
            r.nmembers = pm.nmembers;
            r.npairs = pm.npairs;
            r.packed = true;
            if pm.nkeys > 0 {
                sift_pg_base::guard::copy_opt(pm.scope_keys, ks, pm.nkeys as usize);
            }
            if pm.nmembers > 0 {
                sift_pg_base::guard::copy_opt(pm.member_ids, ms, pm.nmembers as usize);
            }
            sift_pg_base::guard::copy_opt(pm.offsets, of, pm.nmembers as usize + 1);
            if pm.npairs > 0 {
                sift_pg_base::guard::copy_opt(pm.key_ordinals, or, pm.npairs as usize);
            }
            (r.nsingle, r.repeat) = pair_share_scan_stats(
                opt_slice(pm.offsets, pm.nmembers as usize + 1),
                opt_slice(pm.key_ordinals, pm.npairs as usize),
            );
            r.has_multi = sift_spm_first_multi(pm, &mut r.first_multi);
            r
        };
        sref.from_btree = pm.from_btree;
        sref
    }
}
fn emit_member_span(p: &mut PPages, sp: SiftScopeMemberSpanC) -> Result<(), SiftError> {
    if p.sref.npairs == 0 {
        return Ok(());
    }
    if sp.end - sp.first == 1 {
        p.sref.nsingle += 1;
    } else if !p.sref.has_multi {
        p.sref.has_multi = true;
        p.sref.first_multi = sp.id;
    }
    let slot = (p.sref.nmembers as usize) % F2B_FAN;
    p.mem.data[0][slot] = sp;
    p.sref.nmembers += 1;
    if (p.sref.nmembers as usize).is_multiple_of(F2B_FAN) {
        p.mem.flush()?;
    }
    Ok(())
}
/// The map of sorted pairs that have left the memory, in pages of temporary files.
pub(crate) fn pair_pages(
    pairs: &mut ScopeSpool<'_>,
    multiset: bool,
) -> Result<*mut SiftScopePairMapC, sift_host::SiftError> {
    // SAFETY: the pages are this map's, and it owns their files.
    unsafe {
        let (cx, p_ptr) = alloc_ppages_in_cx(c"scope pair pages")?;
        let p = &mut *p_ptr;
        Phase::NewPages.visit();
        sift_pg_fileset_init_files(
            sift_pg_base::pg::context(cx.cast()),
            &mut *p.sref.files.as_mut_ptr().cast(),
            &mut p.mem.file,
            &mut p.keys.file,
            &mut p.ords.file,
        )?;
        let pm_raw = crate::f2::scope::store::common::host_palloc(size_of::<SiftScopePairMapC>(), true)?;
        let pm = pm_raw.cast::<SiftScopePairMapC>();
        Phase::PairPages.visit();
        let mut prev = 0i64;
        let Some(keys) = pairs.sorted_keys() else {
            return Err(sift_host::SiftError::invariant("scope pairs in pages without their keys"));
        };
        while let Some((key, _id)) = keys.next_pair()? {
            if p.sref.nkeys == 0 || prev != key {
                let slot = (p.sref.nkeys as usize) % F2B_FAN;
                p.keys.data[0][slot] = key;
                p.sref.nkeys += 1;
                if (p.sref.nkeys as usize) % F2B_FAN == 0 {
                    p.keys.flush()?;
                }
            }
            prev = key;
        }
        if (p.sref.nkeys as usize) % F2B_FAN != 0 {
            p.keys.flush()?;
        }
        p.keys.start_reading();
        let mut sp = SiftScopeMemberSpanC::default();
        while let Some((id, key)) = pairs.next_pair()? {
            if p.sref.npairs == 0 || id != sp.id {
                emit_member_span(p, sp)?;
                sp = SiftScopeMemberSpanC { id, first: p.sref.npairs, end: p.sref.npairs };
            } else if prev == key {
                if !multiset {
                    continue;
                }
                p.sref.repeat = true;
            }
            prev = key;
            let ord =
                sift_host::sort::try_binary_search_u64(0, u64::from(p.sref.nkeys), |mid| Ok(p.key(mid)?.cmp(&key)))?
                    .map_err(|_| SiftError::invariant("scope pair missing from key directory"))?;
            p.ords.data[0][p.sref.npairs as usize % F2B_ORDS_PER_BLK] = ord as u32;
            p.sref.npairs += 1;
            if (p.sref.npairs as usize) % F2B_ORDS_PER_BLK == 0 {
                p.ords.flush()?;
            }
            sp.end = p.sref.npairs;
        }
        emit_member_span(p, sp)?;
        Phase::FinishPages.visit();
        if (p.sref.nmembers as usize) % F2B_FAN != 0 {
            p.mem.flush()?;
        }
        if (p.sref.npairs as usize) % F2B_ORDS_PER_BLK != 0 {
            p.ords.flush()?;
        }
        pil(p);
        for lv in 1..=(p.top.max(0) as usize).min(F2B_LVL - 1) {
            let mut ls = u64::MAX;
            let cnt_lv = p.cnt[lv];
            let cnt_prev = p.cnt[lv - 1];
            let base_prev = p.base[lv - 1];
            let mut tmp = [SiftScopeMemberSpanC::default(); F2B_FAN];
            for i in 0..cnt_lv {
                let n = (F2B_FAN as u32).min(cnt_prev - i * F2B_FAN as u32);
                p.reads.load(p.mem.file, base_prev + u64::from(i), &mut ls, &mut tmp, &p.probe)?;
                p.mem.data[0][i as usize % F2B_FAN].id = tmp[n as usize - 1].id;
                if ((i + 1) as usize).is_multiple_of(F2B_FAN) || i + 1 == cnt_lv {
                    p.mem.flush()?;
                }
            }
        }
        p.mem.start_reading();
        p.ords.start_reading();
        *pm = pview(&mut *p);
        Ok(pm)
    }
}
pub(crate) unsafe fn build_pairs(
    heap: &HostRel,
    ix: &HostRel,
    sc: &super::cfg::structs::CScopeCfgFull,
    snap: *mut sift_abi::HostSnap,
) -> Result<*mut SiftScopePairMapC, sift_host::SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        let io = || {
            use sift_pg_f2_storage::storage::root::tail::prims::{CTailIoSnap, sift_f2s3_tail_io_snap};
            let mut snap = CTailIoSnap::default();
            {
                sift_f2s3_tail_io_snap(&mut snap)
            };
            snap
        };
        #[cfg(feature = "testing")]
        let before = io();
        {
            let km = super::pairs_rt::key_map(
                core::ptr::from_ref(heap).cast_mut(),
                core::ptr::from_ref(ix).cast_mut(),
                &*sc.spec,
                true,
            )?;
            let (leads, _rt) = pairs_lead(heap, ix, sc)?;
            let pm = load_pairs(heap, ix, sc, snap, km, true)?;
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
            Ok(pm)
        }
    }
}
