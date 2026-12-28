use crate::f2::storage::tier::curl_policy::CSiftCurlReq;
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::{c_char, c_long};
use core::ptr;
use sift_f2_tier::fc_shm::{CurlHeaderAction, curl_parse_header_line};
pub(crate) unsafe fn tier_curl_parse_hdr_raw(
    line: *const c_char,
    len: usize,
    hdr_status: *mut c_long,
    retry_after_s: *mut c_long,
    r: &mut CSiftCurlReq,
) {
    unsafe {
        let (bytes, req) = (opt_slice(line.cast::<u8>(), len), r);
        let text = core::str::from_utf8(bytes).unwrap_or("");
        match curl_parse_header_line(text, req.has_content_range, req.etag.len()) {
            CurlHeaderAction::None => {}
            CurlHeaderAction::HttpStatus(st) => {
                hdr_status.write(c_long::try_from(st).unwrap_or(0));
                req.has_content_range = false;
                req.bad_content_range = false;
                req.cr_start = 0;
                req.cr_end = 0;
                req.cr_total = u64::MAX;
            }
            CurlHeaderAction::ContentLength(cl) => {
                req.content_length = cl;
            }
            CurlHeaderAction::ContentRangeOk { start, end, total } => {
                req.cr_start = start;
                req.cr_end = end;
                req.cr_total = total;
                req.has_content_range = true;
            }
            CurlHeaderAction::ContentRangeBad => {
                req.bad_content_range = true;
            }
            CurlHeaderAction::RetryAfterSecs(secs) => {
                retry_after_s.write(c_long::try_from(secs).unwrap_or(0));
            }
            CurlHeaderAction::Etag(tag) => {
                let tb = tag.as_bytes();
                let n = tb.len().min(req.etag.len().saturating_sub(1));
                ptr::copy_nonoverlapping(tb.as_ptr().cast::<c_char>(), req.etag.as_mut_ptr(), n);
                req.etag[n] = 0;
            }
        }
    }
}
struct RefsCacheSlot {
    spc_oid: u32,
    db_oid: u32,
    rel_number: u32,
    dir_gen: u64,
    used: u64,
    refs: Vec<SiftTierPartRefC>,
}
struct TierRefsCache {
    slots: [Option<RefsCacheSlot>; 8],
    clock: u64,
}
impl TierRefsCache {
    const fn new() -> Self {
        Self {
            slots: [None, None, None, None, None, None, None, None],
            clock: 0,
        }
    }
    fn find_match(
        &mut self,
        spc: u32,
        db: u32,
        rel: u32,
        dir_gen: u64,
        n: usize,
    ) -> Option<&[SiftTierPartRefC]> {
        for slot in self.slots.iter_mut().flatten() {
            if slot.spc_oid == spc
                && slot.db_oid == db
                && slot.rel_number == rel
                && slot.dir_gen == dir_gen
                && slot.refs.len() == n
            {
                self.clock = self.clock.wrapping_add(1);
                slot.used = self.clock;
                return Some(&slot.refs);
            }
        }
        None
    }
    fn store(
        &mut self,
        spc: u32,
        db: u32,
        rel: u32,
        dir_gen: u64,
        refs: Vec<SiftTierPartRefC>,
    ) -> *const SiftTierPartRefC {
        let mut victim = 0usize;
        let mut oldest = u64::MAX;
        for (i, slot) in self.slots.iter().enumerate() {
            match slot {
                Some(s) if s.spc_oid == spc && s.db_oid == db && s.rel_number == rel => {
                    victim = i;
                    break;
                }
                Some(s) => {
                    if s.used < oldest {
                        oldest = s.used;
                        victim = i;
                    }
                }
                None => {
                    if 0 < oldest {
                        oldest = 0;
                        victim = i;
                    }
                }
            }
        }
        self.clock = self.clock.wrapping_add(1);
        let used = self.clock;
        self.slots[victim] = Some(RefsCacheSlot {
            spc_oid: spc,
            db_oid: db,
            rel_number: rel,
            dir_gen,
            used,
            refs,
        });
        self.slots[victim]
            .as_ref()
            .map_or(ptr::null(), |s| s.refs.as_ptr())
    }
    fn forget(&mut self, spc: u32, db: u32, rel: u32) {
        for slot in &mut self.slots {
            if let Some(s) = slot
                && s.spc_oid == spc
                && s.db_oid == db
                && s.rel_number == rel
            {
                *slot = None;
            }
        }
    }
    fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
    }
}
sift_pg_base::pg_backend_local! {
    static TIER_REFS_CACHE: RefCell<TierRefsCache> = const { RefCell::new(TierRefsCache::new()) };
}
pub(crate) fn refs_cache_get(
    spc: u32,
    db: u32,
    rel: u32,
    dir_gen: u64,
    n: usize,
) -> *const SiftTierPartRefC {
    TIER_REFS_CACHE.with(|c| {
        c.borrow_mut()
            .find_match(spc, db, rel, dir_gen, n)
            .map_or(ptr::null(), <[SiftTierPartRefC]>::as_ptr)
    })
}
pub(crate) fn refs_cache_put(
    spc: u32,
    db: u32,
    rel: u32,
    dir_gen: u64,
    refs: &[SiftTierPartRefC],
) -> *const SiftTierPartRefC {
    TIER_REFS_CACHE.with(|c| c.borrow_mut().store(spc, db, rel, dir_gen, refs.to_vec()))
}
pub(crate) struct RefsCacheFindArgs<'a0, 'a1, 'a2> {
    pub(crate) spc: u32,
    pub(crate) db: u32,
    pub(crate) rel: u32,
    pub(crate) dir_gen: u64,
    pub(crate) n: usize,
    pub(crate) part_gens: &'a0 [u64],
    pub(crate) refs_out: &'a1 mut [SiftTierPartRefC],
    pub(crate) found_out: &'a2 mut [bool],
}
pub(crate) fn refs_cache_find(
    RefsCacheFindArgs {
        spc,
        db,
        rel,
        dir_gen,
        n,
        part_gens,
        refs_out,
        found_out,
    }: RefsCacheFindArgs<'_, '_, '_>,
) -> Option<usize> {
    TIER_REFS_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let slice = cache.find_match(spc, db, rel, dir_gen, n)?;
        let mut nfound = 0usize;
        for (i, &pg) in part_gens.iter().enumerate() {
            if let Ok(idx) = slice.binary_search_by_key(&pg, |r| r.part_gen) {
                refs_out[i] = slice[idx];
                found_out[i] = true;
                nfound += 1;
            } else {
                found_out[i] = false;
            }
        }
        Some(nfound)
    })
}
pub(crate) fn refs_cache_forget(spc: u32, db: u32, rel: u32, clear_all: bool) {
    TIER_REFS_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if clear_all {
            cache.clear();
        } else {
            cache.forget(spc, db, rel);
        }
    });
}
