//! UNIQUE sift index probing, locking, twin discovery, and build-time duplicate
//! detection (`bm25_unique.c` cutover).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::mig_heavy::unique::{Probe, UniqueHost, probe_locked};
use sift_host::SiftError;

use crate::bm25_engine::analyze::sift_term_hash;
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::{host_try, opt_slice};
use crate::r3_bm25_ffi::pg_a::host_a::{
    Bm25aDirMeta, Bm25aIndexInfo, Bm25aProbeRowOut, Bm25aScanKey, bm25a_am_scan_get_key,
    bm25a_analyzer_cfg_from_index_try, bm25a_doc_keys_init_try, bm25a_index_info,
    bm25a_mcxt_create_try, bm25a_mcxt_current, bm25a_mcxt_delete_try, bm25a_mcxt_mem_allocated,
    bm25a_mcxt_reset_try, bm25a_mcxt_set_parent, bm25a_mem_sample, bm25a_palloc_try, bm25a_pfree,
    bm25a_phase_visit, bm25a_tids_to_pg_list_try, bm25a_unique_dir_entry,
    bm25a_unique_dir_read_try, bm25a_unique_duplicate_try, bm25a_unique_fetch_begin_try,
    bm25a_unique_fetch_end, bm25a_unique_fetch_row_values_try, bm25a_unique_lock_try,
    bm25a_unique_probe_row_try, bm25a_unique_prober_close, bm25a_unique_prober_open_try,
    bm25a_unique_seg_close, bm25a_unique_seg_open_try, bm25a_unique_tsort_begin_try,
    bm25a_unique_tsort_end, bm25a_unique_tsort_next_try, bm25a_unique_tsort_perform_try,
    bm25a_unique_tsort_put_try, bm25a_unique_wait_try, bm25a_work_mem_kb,
};
use crate::r3_bm25_ffi::pg_a::{
    check_interrupts, doc::keys_unique_impl, guarded_call, pack_tid, pg_call, register_box_drop,
    unpack_tid, with_mcxt,
};
use crate::r3_bm25_ffi::pg_doc_api::sift_bm25_unique_term;
use crate::r3_bm25_ffi::seg_abi::CSiftSegment;

#[repr(C)]
struct CSiftWbufDoc {
    tid: [u16; 3],
    dl: u16,
    nfields: u8,
    field_dl: *const u16,
    nterms: u32,
    deleted: bool,
    has_pos: bool,
    hash: *const u32,
    tf: *const u8,
    len: *const u8,
    terms: *const c_char,
    poslen: *const u16,
    pos: *const u8,
}

unsafe extern "C" {
    fn sift_wbuf_open(
        index: *mut c_void,
        entry: *const SiftSegEntry,
        mcxt: *mut c_void,
        filter: Option<unsafe extern "C" fn(*mut c_void, *const u64, c_int) -> bool>,
        filter_arg: *mut c_void,
    ) -> *mut c_void;
    fn sift_wbuf_next(r: *mut c_void, doc: *mut CSiftWbufDoc) -> bool;
    fn sift_wbuf_close(r: *mut c_void);
}

unsafe extern "C" fn unique_bloom_cb(arg: *mut c_void, bloom: *const u64, nwords: c_int) -> bool {
    let words = unsafe { opt_slice(bloom, nwords.max(0) as usize) };
    let h = unsafe { *arg.cast::<u32>() };
    sift_bm25::wbuf_codec::wbuf_bloom_has(words, h)
}

fn scan_seg_candidates(
    seg: *mut c_void,
    term: &[u8; SIFT_UNIQUE_TERM_BYTES],
    cx: *mut c_void,
    found: &mut Vec<u64>,
) -> Result<(), SiftError> {
    let mut info: crate::flip1_bm25::SiftTermInfo = unsafe { core::mem::zeroed() };
    let hit = guarded_call(|| unsafe {
        crate::r3_bm25_ffi::seg_live_api::sift_seg_lookup(
            seg.cast(),
            term.as_ptr().cast(),
            SIFT_UNIQUE_TERM_BYTES as c_int,
            &mut info,
        )
    })?;
    if !hit {
        return Ok(());
    }
    let cur = guarded_call(|| unsafe {
        let sr = (&raw mut (*seg.cast::<CSiftSegment>()).sr).cast();
        let pc = crate::flip1_bm25::posting_api::sift_post_open(sr, &info, cx);
        crate::flip1_bm25::posting_api::sift_post_cursor(pc)
    })?;
    let mut sb = unsafe { (*(*seg.cast::<CSiftSegment>()).hdr).sb_lo };
    loop {
        let g = guarded_call(|| unsafe { (*cur).seek.map_or(ptr::null(), |f| f(cur, sb)) })?;
        if g.is_null() {
            break;
        }
        let gr = unsafe { &*g };
        let gid = gr.gid;
        let gw = gr.w as usize;
        let mut row = gr.off;
        for w in 0..sift_bm25::SIFT_PAGEMASK_WORDS {
            let mut pages = gr.pages[w];
            while pages != 0 {
                let page = w * 64 + (pages.trailing_zeros() as usize);
                pages &= pages - 1;
                let mut mask = [0u64; sift_abi::format::SIFT_OFFMASK_WORDS];
                let mb = unsafe {
                    core::slice::from_raw_parts_mut(
                        mask.as_mut_ptr().cast::<u8>(),
                        gw.min(sift_abi::format::SIFT_OFFMASK_WORDS * 8),
                    )
                };
                mb.copy_from_slice(unsafe { opt_slice(row, mb.len()) });
                row = unsafe { row.add(gw) };
                guarded_call(|| unsafe {
                    crate::r3_bm25_ffi::seg_live_api::sift_seg_live_mask(
                        seg.cast(),
                        gid,
                        page as c_int,
                        mask.as_mut_ptr(),
                    );
                })?;
                let base =
                    (u64::from(gid) * (1u64 << sift_bm25::SIFT_SB_SHIFT) + page as u64) << 16;
                for (j, &mw) in mask.iter().enumerate() {
                    let mut m = mw;
                    while m != 0 {
                        let off = (j * 64 + (m.trailing_zeros() as usize) + 1) as u64;
                        found.push(base | off);
                        m &= m - 1;
                    }
                }
            }
        }
        unsafe {
            crate::r3_core_ffi::reader::sift_sr_unlock(
                (&raw mut (*seg.cast::<CSiftSegment>()).sr).cast(),
            );
        }
        check_interrupts()?;
        sb = gid + 1;
    }
    Ok(())
}

fn scan_wbuf_candidates(
    index: *mut c_void,
    entry: &SiftSegEntry,
    term: &[u8; SIFT_UNIQUE_TERM_BYTES],
    mut hash: u32,
    cx: *mut c_void,
    found: &mut Vec<u64>,
) -> Result<(), SiftError> {
    let r = guarded_call(|| unsafe {
        sift_wbuf_open(
            index,
            entry,
            cx,
            Some(unique_bloom_cb),
            (&raw mut hash).cast::<c_void>(),
        )
    })?;
    let res = (|| {
        let mut doc: CSiftWbufDoc = unsafe { core::mem::zeroed() };
        while guarded_call(|| unsafe { sift_wbuf_next(r, &mut doc) })? {
            check_interrupts()?;
            if doc.deleted {
                continue;
            }
            let n = doc.nterms as usize;
            let hs = unsafe { opt_slice(doc.hash, n) };
            let ls = unsafe { opt_slice(doc.len, n) };
            let total: usize = ls.iter().map(|&l| usize::from(l)).sum();
            let ts = unsafe { opt_slice(doc.terms.cast::<u8>(), total) };
            if sift_bm25::mig_heavy::unique::doc_has_term(hs, ls, ts, hash, term) {
                let blk = (u32::from(doc.tid[0]) << 16) | u32::from(doc.tid[1]);
                found.push(pack_tid(blk, doc.tid[2]));
            }
        }
        Ok(())
    })();
    unsafe { sift_wbuf_close(r) };
    res
}

const INDEX_MAX_KEYS: usize = 32;
const SIFT_UNIQUE_TERM_BYTES: usize = 9;
const UNIQUE_CHECK_YES: c_int = 1;
const UNIQUE_CHECK_EXISTING: c_int = 3;
const VISIT_UNIQUE_SEEN_GENS: c_int = 1;
const VISIT_UNIQUE_CANDIDATES: c_int = 2;

#[inline]
fn key_lock_tid(key: u64) -> (u32, u16) {
    ((key >> 16) as u32, ((key % u64::from(u16::MAX)) + 1) as u16)
}

struct CachedSeg {
    seg: *mut c_void,
    mcxt: *mut c_void,
}

struct Prober {
    index: *mut c_void,
    heap: *mut c_void,
    info: *mut c_void,
    estate: *mut c_void,
    slot: *mut c_void,
    fetch: *mut c_void,
    predicate: *mut c_void,
    segcx: *mut c_void,
    dir_version: u32,
    held: usize,
    segs: Vec<Option<CachedSeg>>,
    segs_valid: bool,
}

impl Prober {
    fn open(heap: *mut c_void, index: *mut c_void, segcx: *mut c_void) -> Result<Self, SiftError> {
        let (mut info, mut estate, mut slot, mut fetch, mut pred) = (
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        host_try(|eb| unsafe {
            bm25a_unique_prober_open_try(
                heap,
                index,
                !segcx.is_null(),
                &mut info,
                &mut estate,
                &mut slot,
                &mut fetch,
                &mut pred,
                eb,
            )
        })?;
        Ok(Self {
            index,
            heap,
            info,
            estate,
            slot,
            fetch,
            predicate: pred,
            segcx,
            dir_version: 0,
            held: 0,
            segs: Vec::new(),
            segs_valid: false,
        })
    }

    fn close_handles(&mut self) {
        if !self.estate.is_null() {
            unsafe { bm25a_unique_prober_close(self.fetch, self.slot, self.estate) };
            self.fetch = ptr::null_mut();
            self.slot = ptr::null_mut();
            self.estate = ptr::null_mut();
        }
    }

    fn probe_row(
        &mut self,
        blk: u32,
        off: u16,
        values: *const u64,
        isnull: *const bool,
    ) -> Result<Bm25aProbeRowOut, SiftError> {
        let mut out = Bm25aProbeRowOut::default();
        host_try(|eb| unsafe {
            bm25a_unique_probe_row_try(
                self.index,
                self.info,
                self.estate,
                self.slot,
                self.fetch,
                self.predicate,
                blk,
                off,
                values,
                isnull,
                &mut out,
                eb,
            )
        })?;
        Ok(out)
    }
}

impl Drop for Prober {
    fn drop(&mut self) {
        self.close_handles();
    }
}

unsafe extern "C" fn push_cand_cb(ctx: *mut c_void, key: u64) {
    let v = unsafe { &mut *(ctx.cast::<Vec<u64>>()) };
    v.push(key);
}

struct DirSnapshotInfo {
    version: u32,
    imm_gens: HashSet<u64>,
}

fn scan_candidates(
    p: &mut Prober,
    key: u64,
    layout: u32,
    all: bool,
    seen: Option<&DirSnapshotInfo>,
    cx: *mut c_void,
) -> Result<(Vec<u64>, DirSnapshotInfo), SiftError> {
    unsafe { bm25a_phase_visit(VISIT_UNIQUE_CANDIDATES) };
    let mut term = [0u8; SIFT_UNIQUE_TERM_BYTES];
    unsafe { sift_bm25_unique_term(key, term.as_mut_ptr().cast::<c_char>()) };
    let hash = unsafe {
        sift_term_hash(
            term.as_ptr().cast::<c_char>(),
            SIFT_UNIQUE_TERM_BYTES as c_int,
        )
    };

    let mut dir = ptr::null_mut();
    let mut meta = Bm25aDirMeta::default();
    host_try(|eb| unsafe { bm25a_unique_dir_read_try(p.index, layout, &mut dir, &mut meta, eb) })?;

    let mut segcx = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_mcxt_create_try(cx, c"sift unique key probe".as_ptr(), true, &mut segcx, eb)
    })?;

    let res = (|| {
        let nsegs = meta.nsegs.max(0) as usize;
        let budget = (unsafe { bm25a_work_mem_kb() }.max(0) as usize) * 1024;
        if let Some(s) = seen {
            if s.version != meta.version {
                unsafe { bm25a_phase_visit(VISIT_UNIQUE_SEEN_GENS) };
            }
        }
        if !p.segcx.is_null() && (!p.segs_valid || p.dir_version != meta.version) {
            host_try(|eb| unsafe { bm25a_mcxt_reset_try(p.segcx, eb) })?;
            p.segs.clear();
            let ptr_bytes = nsegs.max(1) * core::mem::size_of::<*mut c_void>();
            if ptr_bytes <= budget {
                p.segs.resize_with(nsegs, || None);
                p.segs_valid = true;
            } else {
                p.segs_valid = false;
            }
            p.held = unsafe { bm25a_mcxt_mem_allocated(p.segcx, false) };
            p.dir_version = meta.version;
        }

        let mut found: Vec<u64> = Vec::new();
        let mut cur_gens = HashSet::new();
        for i in 0..nsegs {
            let mut e = SiftSegEntry::default();
            unsafe { bm25a_unique_dir_entry(dir, i as c_int, &mut e) };
            if e.kind == SIFT_SEG_IMMUTABLE {
                cur_gens.insert(e.seg_gen);
                if let Some(s) = seen {
                    if s.version == meta.version || s.imm_gens.contains(&e.seg_gen) {
                        continue;
                    }
                }
                let cached = if p.segs_valid && i < p.segs.len() {
                    p.segs[i].take()
                } else {
                    None
                };
                let (seg, seg_mcxt, is_dedicated) = if let Some(cs) = cached {
                    p.held = p
                        .held
                        .saturating_sub(unsafe { bm25a_mcxt_mem_allocated(cs.mcxt, false) });
                    (cs.seg, cs.mcxt, true)
                } else if p.segs_valid && p.held < budget {
                    let (mut s, mut mc) = (ptr::null_mut(), ptr::null_mut());
                    host_try(|eb| unsafe {
                        bm25a_unique_seg_open_try(p.index, &e, false, segcx, &mut s, &mut mc, eb)
                    })?;
                    (s, mc, true)
                } else {
                    let (mut s, mut mc) = (ptr::null_mut(), ptr::null_mut());
                    host_try(|eb| unsafe {
                        bm25a_unique_seg_open_try(p.index, &e, true, segcx, &mut s, &mut mc, eb)
                    })?;
                    (s, mc, false)
                };
                let scan_res = scan_seg_candidates(seg, &term, segcx, &mut found);
                unsafe { bm25a_unique_seg_close(seg) };
                if is_dedicated {
                    let bytes = unsafe { bm25a_mcxt_mem_allocated(seg_mcxt, false) };
                    if scan_res.is_ok() && p.held + bytes <= budget && i < p.segs.len() {
                        unsafe { bm25a_mcxt_set_parent(seg_mcxt, p.segcx) };
                        p.segs[i] = Some(CachedSeg {
                            seg,
                            mcxt: seg_mcxt,
                        });
                        p.held += bytes;
                    } else {
                        let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(seg_mcxt, eb) });
                    }
                }
                scan_res?;
            } else if all || seen.is_some() {
                scan_wbuf_candidates(p.index, &e, &term, hash, segcx, &mut found)?;
            }
            host_try(|eb| unsafe { bm25a_mcxt_reset_try(segcx, eb) })?;
        }
        Ok((
            found,
            DirSnapshotInfo {
                version: meta.version,
                imm_gens: cur_gens,
            },
        ))
    })();
    let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(segcx, eb) });
    res
}

struct LockedProbeHost<'a> {
    p: &'a mut Prober,
    values: *const u64,
    isnull: *const bool,
    self_key: u64,
    lock_blk: u32,
    lock_off: u16,
    key: u64,
    attempt_cx: *mut c_void,
    layout: u32,
    imm_seen: Option<DirSnapshotInfo>,
    found: Vec<u64>,
    xwait: u32,
    at_blk: u32,
    at_off: u16,
    token: u32,
}

impl UniqueHost for LockedProbeHost<'_> {
    fn begin_attempt(&mut self) -> Result<(), SiftError> {
        host_try(|eb| unsafe { bm25a_mcxt_reset_try(self.attempt_cx, eb) })?;
        check_interrupts()?;
        self.xwait = 0;
        self.token = 0;
        self.imm_seen = None;
        self.found.clear();
        Ok(())
    }

    fn candidates(&mut self, under_lock: bool) -> Result<usize, SiftError> {
        let seen = if under_lock {
            self.imm_seen.as_ref()
        } else {
            None
        };
        let (cands, snap) =
            scan_candidates(self.p, self.key, self.layout, false, seen, self.attempt_cx)?;
        if !under_lock {
            self.imm_seen = Some(snap);
        }
        self.found = cands;
        Ok(self.found.len())
    }

    fn probe(&mut self, candidate: usize) -> Result<Probe, SiftError> {
        let cand_key = self.found[candidate];
        if cand_key == self.self_key {
            return Ok(Probe::Free);
        }
        let (blk, off) = unpack_tid(cand_key);
        let before = self.xwait;
        let out = self.p.probe_row(blk, off, self.values, self.isnull)?;
        if out.status == 2 {
            self.xwait = out.xwait;
            self.token = out.token;
            if self.xwait != before {
                self.at_blk = blk;
                self.at_off = off;
            }
            return Ok(Probe::Wait);
        }
        if out.status == 1 {
            return Ok(Probe::Duplicate);
        }
        Ok(Probe::Free)
    }

    fn lock(&mut self) -> Result<(), SiftError> {
        host_try(|eb| unsafe {
            bm25a_unique_lock_try(self.p.index, self.lock_blk, self.lock_off, false, eb)
        })
    }

    fn unlock(&mut self) -> Result<(), SiftError> {
        host_try(|eb| unsafe {
            bm25a_unique_lock_try(self.p.index, self.lock_blk, self.lock_off, true, eb)
        })
    }

    fn wait(&mut self) -> Result<(), SiftError> {
        host_try(|eb| unsafe {
            bm25a_unique_wait_try(
                self.p.heap,
                self.xwait,
                self.token,
                self.at_blk,
                self.at_off,
                eb,
            )
        })
    }
}

fn unique_check_impl(
    p: &mut Prober,
    values: *const u64,
    isnull: *const bool,
    self_blk: u32,
    self_off: u16,
    check: c_int,
    key: u64,
    layout: u32,
) -> Result<bool, SiftError> {
    let (lock_blk, lock_off) = key_lock_tid(key);
    let mut fetch = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_unique_fetch_begin_try(p.heap, &mut fetch, eb) })?;
    p.fetch = fetch;

    let probe_res = (|| {
        let attempt_cx = crate::r3_bm25_ffi::pg_a::create_sub_mcxt(c"sift unique attempt", true)?;
        let r = with_mcxt(attempt_cx, || {
            let mut host = LockedProbeHost {
                p,
                values,
                isnull,
                self_key: pack_tid(self_blk, self_off),
                lock_blk,
                lock_off,
                key,
                attempt_cx,
                layout,
                imm_seen: None,
                found: Vec::new(),
                xwait: 0,
                at_blk: 0,
                at_off: 0,
                token: 0,
            };
            probe_locked(&mut host)
        });
        let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(attempt_cx, eb) });
        r
    })();

    unsafe { bm25a_unique_fetch_end(p.slot, p.fetch) };
    p.fetch = ptr::null_mut();
    let duplicated = probe_res?;
    if check == UNIQUE_CHECK_EXISTING {
        host_try(|eb| unsafe { bm25a_unique_lock_try(p.index, lock_blk, lock_off, true, eb) })?;
    }
    if duplicated && (check == UNIQUE_CHECK_YES || check == UNIQUE_CHECK_EXISTING) {
        host_try(|eb| unsafe {
            bm25a_unique_duplicate_try(p.heap, p.index, values, isnull, false, eb)
        })?;
    }
    Ok(!duplicated)
}

pub(crate) fn unique_twins_vec(
    index: *mut c_void,
    heap: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
) -> Result<Vec<u64>, SiftError> {
    let mut values = [0u64; INDEX_MAX_KEYS];
    let mut isnull = [false; INDEX_MAX_KEYS];
    for k in 0..nkeys {
        let mut sk = Bm25aScanKey::default();
        unsafe { bm25a_am_scan_get_key(keys, k, &mut sk) };
        let idx = (sk.attno - 1).max(0) as usize;
        if idx < INDEX_MAX_KEYS {
            values[idx] = sk.arg;
            isnull[idx] = sk.is_null;
        }
    }
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(index, &mut info) };
    if !info.is_unique {
        return Ok(Vec::new());
    }
    let cur_cx = unsafe { bm25a_mcxt_current() };
    let mut dkeys_buf = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_palloc_try(cur_cx, 4096, true, false, &mut dkeys_buf, eb) })?;
    host_try(|eb| unsafe { bm25a_doc_keys_init_try(index, dkeys_buf, cur_cx, true, eb) })?;
    let Some(key) = keys_unique_impl(dkeys_buf, values.as_ptr(), isnull.as_ptr())? else {
        unsafe { bm25a_pfree(dkeys_buf) };
        return Ok(Vec::new());
    };
    unsafe { bm25a_pfree(dkeys_buf) };
    let mut cfg = crate::r3_bm25_ffi::pg_a::zeroed_analyzer_cfg();
    host_try(|eb| unsafe { bm25a_analyzer_cfg_from_index_try(index, &mut cfg, eb) })?;
    let mut p = Prober::open(heap, index, ptr::null_mut())?;
    let (cands, _) = scan_candidates(&mut p, key, cfg.hash, true, None, cur_cx)?;
    let mut twins = Vec::new();
    for cand in cands {
        let (blk, off) = unpack_tid(cand);
        let out = p.probe_row(blk, off, values.as_ptr(), isnull.as_ptr())?;
        if out.status != 0 {
            twins.push(cand);
        }
    }
    Ok(twins)
}

/* ---- Build-time unique checker (`SiftUniqueBuild`) ---- */

pub(crate) struct UniqueBuilder {
    heap: *mut c_void,
    index: *mut c_void,
    desc: *mut c_void,
    sort: *mut c_void,
    put: *mut c_void,
    finished: bool,
}

impl UniqueBuilder {
    pub(crate) fn begin(
        heap: *mut c_void,
        index: *mut c_void,
        cx: *mut c_void,
        budget: usize,
    ) -> Result<Self, SiftError> {
        let work_kb: c_int = if budget <= (256usize << 10) {
            64
        } else {
            (budget / 1024).max(64) as c_int
        };
        let (mut desc, mut sort, mut put) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        with_mcxt(cx, || {
            host_try(|eb| unsafe {
                bm25a_unique_tsort_begin_try(work_kb, &mut desc, &mut sort, &mut put, eb)
            })
        })?;
        Ok(Self {
            heap,
            index,
            desc,
            sort,
            put,
            finished: false,
        })
    }

    pub(crate) fn add(&mut self, blk: u32, off: u16, key: u64) -> Result<(), SiftError> {
        host_try(|eb| unsafe {
            bm25a_unique_tsort_put_try(self.sort, self.put, key as i64, blk, off, eb)
        })
    }

    pub(crate) fn finish(&mut self) -> Result<(), SiftError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let mut p = Prober::open(self.heap, self.index, ptr::null_mut())?;
        let row = Prober::open(self.heap, self.index, ptr::null_mut())?;
        unsafe { bm25a_mem_sample() };
        let mut got = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_unique_tsort_perform_try(self.desc, self.sort, &mut got, eb)
        })?;
        unsafe { bm25a_mem_sample() };

        let res = (|| {
            let mut same: Vec<u64> = Vec::new();
            let mut cur_key = 0i64;
            let mut values = [0u64; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            loop {
                let (mut k, mut blk, mut off, mut ok) = (0i64, 0u32, 0u16, false);
                host_try(|eb| unsafe {
                    bm25a_unique_tsort_next_try(
                        self.sort, got, &mut k, &mut blk, &mut off, &mut ok, eb,
                    )
                })?;
                if !ok {
                    break;
                }
                check_interrupts()?;
                if !same.is_empty() && k == cur_key {
                    let mut fetched = false;
                    host_try(|eb| unsafe {
                        bm25a_unique_fetch_row_values_try(
                            row.info,
                            row.estate,
                            row.slot,
                            row.fetch,
                            blk,
                            off,
                            values.as_mut_ptr(),
                            isnull.as_mut_ptr(),
                            &mut fetched,
                            eb,
                        )
                    })?;
                    if fetched {
                        for &twin in &same {
                            let (tblk, toff) = unpack_tid(twin);
                            let out = p.probe_row(tblk, toff, values.as_ptr(), isnull.as_ptr())?;
                            if out.status != 0 {
                                host_try(|eb| unsafe {
                                    bm25a_unique_duplicate_try(
                                        p.heap,
                                        p.index,
                                        values.as_ptr(),
                                        isnull.as_ptr(),
                                        true,
                                        eb,
                                    )
                                })?;
                            }
                        }
                    }
                } else {
                    same.clear();
                    cur_key = k;
                }
                same.push(pack_tid(blk, off));
            }
            Ok(())
        })();
        unsafe { bm25a_unique_tsort_end(self.sort, self.put, got) };
        self.sort = ptr::null_mut();
        self.put = ptr::null_mut();
        res
    }
}

impl Drop for UniqueBuilder {
    fn drop(&mut self) {
        if !self.sort.is_null() {
            unsafe { bm25a_unique_tsort_end(self.sort, self.put, ptr::null_mut()) };
        }
    }
}

/* ---- Direct C-linkage entrypoints (non-dlsym) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_unique_probe(
    heap: *mut c_void,
    index: *mut c_void,
    cx: *mut c_void,
) -> *mut c_void {
    pg_call(index, || {
        with_mcxt(cx, || {
            let mut segcx = ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_mcxt_create_try(cx, c"sift unique segments".as_ptr(), true, &mut segcx, eb)
            })?;
            let p = Prober::open(heap, index, segcx)?;
            let mut clean_cx = ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_mcxt_create_try(
                    cx,
                    c"sift unique probe cleanup".as_ptr(),
                    false,
                    &mut clean_cx,
                    eb,
                )
            })?;
            let ptr = unsafe { register_box_drop(clean_cx, Box::new(p)) }?;
            Ok(ptr.cast::<c_void>())
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_unique_check(
    prober: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    tid: *const c_void,
    check: c_int,
    key: u64,
    layout: u32,
) -> bool {
    pg_call(ptr::null_mut(), || {
        let p = unsafe { &mut *(prober.cast::<Prober>()) };
        let tp = tid.cast::<u16>();
        let blk = (u32::from(unsafe { *tp }) << 16) | u32::from(unsafe { *tp.add(1) });
        let off = unsafe { *tp.add(2) };
        unique_check_impl(p, values, isnull, blk, off, check, key, layout)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_unique_release(index: *mut c_void, key: u64) {
    pg_call(index, || {
        let (blk, off) = key_lock_tid(key);
        host_try(|eb| unsafe { bm25a_unique_lock_try(index, blk, off, true, eb) })
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_unique_twins(
    index: *mut c_void,
    heap: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
) -> *mut c_void {
    pg_call(index, || {
        let twins = unique_twins_vec(index, heap, keys, nkeys)?;
        let mut list = ptr::null_mut();
        if !twins.is_empty() {
            host_try(|eb| unsafe {
                bm25a_tids_to_pg_list_try(twins.as_ptr(), twins.len(), &mut list, eb)
            })?;
        }
        Ok(list)
    })
}
