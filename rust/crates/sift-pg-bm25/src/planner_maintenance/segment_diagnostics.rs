use super::directory::IndexDirectory;
use super::maint::open_buffer_due;
use super::sql_open::{test_index, wrong_object};
use super::sql_row::{ResultSet, Value, result};
use super::wbuf::wbuf_seal;
use super::wbuf_open::wbuf_summary;
use super::{hook_dispatch, host};
use crate::consts::{SIFT_BIND_SCORE, SIFT_SEG_WBUF_OPEN, SIFT_TBR_EXACT};
use crate::dispatch::{pg_check_interrupts, pg_mcxt_current, pg_pfree};
use crate::eval::{
    sift_plan_set_tidbridge, sift_rs_r3_plan_bind, sift_rs_r3_state_open_dir, sift_rs_r3_state_query, sift_state_close,
};
use crate::guard::opt_slice;
use crate::index_access::in_context;
use crate::posblk::{sift_posblk_get, sift_posblk_open};
use crate::posblk_api::{sift_posblk_leb, sift_posblk_put};
use crate::rank::sift_rs_r3_rank_end;
use crate::rank_abi::Ranker;
use crate::rank_bounds::sift_rs_r3_rank_begin;
use crate::rank_search::sift_rs_r3_rank_next;
use crate::text_index::{self, TextIndex};
use crate::{SIFT_POS_EVERY, SiftPosBlk, SiftPosBytes};
use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, McxtRef};
use sift_pg_core::sys::root::tidbridge::{sift_tidbridge_add_tid, sift_tidbridge_create};
use sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_finalize;
struct Xoshiro {
    s: u64,
}
impl Xoshiro {
    fn new(seed: u64) -> Self {
        Self { s: seed ^ 0x9E37_79B9_7F4A_7C15 }
    }
    fn next_u64(&mut self) -> u64 {
        let mut z = self.s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.s = z;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + (self.next_u64() % (hi - lo + 1))
    }
}
fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
pub(super) fn position_blocks(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    unsafe {
        let args = host::position_args(call);
        let mut rng = Xoshiro::new(args.value);
        let (n, mut bad) = (args.count as i32, 0i64);
        let mcxt = pg_mcxt_current();
        for b in 0..n {
            let k = (1 + rng.range(0, (SIFT_POS_EVERY - 1) as u64)) as usize;
            let mode = (b % 6) as u32;
            let mut cnt = [0u32; SIFT_POS_EVERY];
            let mut off = [0usize; SIFT_POS_EVERY + 1];
            let mut exp = Vec::with_capacity(4096);
            let mut rec = Vec::with_capacity(8192);
            let mut lend = [0usize; SIFT_POS_EVERY];
            for i in 0..k {
                let first = if mode == 5 {
                    (1u32 << 30) + rng.range(0, 1000) as u32
                } else if mode == 0 {
                    0
                } else {
                    ((rng.next_u64() as u32) >> 1) >> (rng.range(0, 30) as u32)
                };
                cnt[i] = if mode == 0 {
                    1
                } else if mode == 4 && i == 0 {
                    3000
                } else if mode == 2 {
                    (1 + rng.range(0, 59)) as u32
                } else {
                    (1 + rng.range(0, 3)) as u32
                };
                let mut pos = first;
                exp.push(pos);
                put_varint(&mut rec, (u64::from(first) << 1) | u64::from(cnt[i] > 1));
                if cnt[i] > 1 {
                    put_varint(&mut rec, u64::from(cnt[i] - 2));
                }
                for _ in 1..cnt[i] {
                    let g = if mode == 3 {
                        rng.range(0, 100_000) as u32
                    } else if mode == 4 {
                        0
                    } else {
                        rng.range(0, 40) as u32
                    };
                    put_varint(&mut rec, u64::from(g));
                    pos = pos.wrapping_add(g + 1);
                    exp.push(pos);
                }
                off[i + 1] = off[i] + (cnt[i] as usize);
            }
            let mut blk = SiftPosBytes { data: ptr::null_mut(), len: 0, cap: 0, mcxt };
            let mut back = SiftPosBytes { data: ptr::null_mut(), len: 0, cap: 0, mcxt };
            sift_posblk_put(rec.as_ptr(), rec.len(), k as u32, &raw mut blk);
            let mut buf = vec![0u8; blk.len + 8];
            sift_pg_base::guard::copy_opt(blk.data, buf.as_mut_ptr(), blk.len);
            let mut same = true;
            let leb_ok = sift_posblk_leb(buf.as_ptr(), blk.len as u32, k as u32, &raw mut back, lend.as_mut_ptr());
            let back_slice = opt_slice(back.data, back.len);
            if !leb_ok || back.len != rec.len() || back_slice != rec.as_slice() || lend[k - 1] != back.len {
                same = false;
            }
            let mut bk: SiftPosBlk = sift_pg_base::zero::FromZeros::new_zeroed();
            if !sift_posblk_open(&raw mut bk, buf.as_ptr(), blk.len as u32, k as u32) {
                same = false;
            }
            let mut idx = 0usize;
            for t in 0..(2 * k) {
                if !same {
                    break;
                }
                let mut v = vec![0u32; bk.cnt[idx] as usize];
                if bk.cnt[idx] != cnt[idx]
                    || !sift_posblk_get(&raw mut bk, idx as u32, v.as_mut_ptr())
                    || v.as_slice() != &exp[off[idx]..off[idx] + cnt[idx] as usize]
                {
                    same = false;
                }
                idx = (idx * 7 + 3 + t) % k;
            }
            if !same {
                bad += 1;
            }
            if blk.len > 0 {
                let mut dmg = vec![0u8; blk.len + 8];
                for _ in 0..64 {
                    sift_pg_base::guard::copy_opt(blk.data, dmg.as_mut_ptr(), blk.len);
                    dmg[blk.len..].fill(0);
                    let pos = rng.range(0, (blk.len - 1) as u64) as usize;
                    dmg[pos] = rng.next_u64() as u8;
                    back.len = 0;
                    let _ = sift_posblk_leb(dmg.as_ptr(), blk.len as u32, k as u32, &raw mut back, lend.as_mut_ptr());
                    if sift_posblk_open(&raw mut bk, dmg.as_ptr(), blk.len as u32, k as u32) {
                        for i in 0..k {
                            let mut v = vec![0u32; bk.cnt[i] as usize];
                            if !sift_posblk_get(&raw mut bk, i as u32, v.as_mut_ptr()) {
                                break;
                            }
                        }
                    }
                }
            }
            if !blk.data.is_null() {
                pg_pfree(blk.data);
            }
            if !back.data.is_null() {
                pg_pfree(back.data);
            }
            host_status!(pg_check_interrupts)?;
        }
        Ok(Some(bad as u64))
    }
}
/* ---- Read stats, wbuf test hooks, bridge test, build mem_sample (`bm25_test.c`) ---- */
pub(super) fn seal_buffer(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let index = test_index(call, true)?;
    let text = TextIndex::of(&index)?.ok_or_else(|| wrong_object(&index, "is not a sift index", None))?;
    let sealed = wbuf_seal(text, true)?;
    Ok(Some(u64::from(sealed != 0)))
}

pub(super) fn buffer_reads(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let index = test_index(call, false)?;
    let text = TextIndex::of(&index)?.ok_or_else(|| wrong_object(&index, "is not a sift index", None))?;
    let dir = IndexDirectory::read(text)?;
    let (mut decoded, mut docs, mut format) = (0, 0, 0);
    for entry in dir.segs.iter().filter(|entry| entry.kind == SIFT_SEG_WBUF_OPEN) {
        docs = wbuf_summary(text, entry)?.0;
        decoded = dir.decoded(text, entry.seg_gen);
        format = i32::from(entry.format);
    }
    let due = open_buffer_due(text, true)?;
    let row = result(call, [Value::count(decoded), Value::count(docs), Value::Bool(due), Value::Int4(format)])?;
    Ok(row)
}

pub(super) fn read_stats(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let reset = host::bool_arg(call);
    let rows = ResultSet::begin(call)?;
    let st = crate::dispatch::stats::snapshot_read_stats(reset);
    let rs_vals: [(&CStr, u64); 38] = [
        (c"dict_block_probes", st.dict_probes),
        (c"dict_scan_blocks", st.dict_scan_blocks),
        (c"dict_fst_queries", st.dict_fst_queries),
        (c"dict_fst_bytes", st.dict_fst_bytes_seen),
        (c"cursors", st.cursors),
        (c"cursor_buffer_bytes", st.curbuf_bytes),
        (c"blobs", st.blobs),
        (c"blob_bytes", st.blob_bytes),
        (c"blob_hits", st.blob_hits),
        (c"inverted_segs", st.inverted_segs),
        (c"bridge_docmap_skips", st.bridge_docmap_skips),
        (c"tail_settled", st.tail_settled),
        (c"tail_widened", st.tail_widened),
        (c"tail_direct", st.tail_direct),
        (c"tail_unioned", st.tail_unioned),
        (c"tail_trimmed", st.tail_trimmed),
        (c"floor_searches", st.floor_searches),
        (c"bmw_window_skips", st.bmw_window_skips),
        (c"bmw_unit_skips", st.bmw_unit_skips),
        (c"bmw_kid_skips", st.bmw_kid_skips),
        (c"pos_ckpt_bytes", st.pos_ckpt_bytes),
        (c"stream_groups", st.stream_groups),
        (c"stream_docs", st.stream_docs),
        (c"zone_drops", st.zone_drops),
        (c"group_tf", st.group_tf),
        (c"rank_streams", st.rank_streams),
        (c"metadata_groups", st.metadata_groups),
        (c"metadata_windows", st.metadata_windows),
        (c"metadata_bytes", st.metadata_bytes),
        (c"resident_groups", st.resident_groups),
        (c"stream_cursor_bytes", st.stream_cursor_bytes),
        (c"block_tf", st.block_tf),
        (c"tf_decoded_postings", st.tf_decoded_postings),
        (c"prefix_passes", st.prefix_passes),
        (c"prefix_dict_scans", st.prefix_dict_scans),
        (c"prefix_windows", st.prefix_windows),
        (c"prefix_direct", st.prefix_direct),
        (c"prefix_peak_postings", st.prefix_peak),
    ];
    let ext = hook_dispatch::stats(reset)?;
    const EXT_NAMES: [&CStr; 59] = [
        c"facet_binds",
        c"facet_chunks",
        c"facet_dict_chunks",
        c"facet_superblocks",
        c"facet_opens",
        c"facet_docs",
        c"facet_terms",
        c"facet_ordered",
        c"facet_consumed",
        c"facet_order_mem_kb",
        c"facet_order_disk_kb",
        c"facet_peak_bytes",
        c"facet_f2_chunks",
        c"facet_f2_sbs",
        c"facet_partials",
        c"facet_visits",
        c"facet_comparisons",
        c"facet_emitted",
        c"facet_nulls",
        c"facet_sort_kb",
        c"facet_handoff_bytes",
        c"facet_partial_disk_kb",
        c"facet_final_disk_kb",
        c"f2_facets",
        c"f2_facet_fallbacks",
        c"uniq_bloom_stores",
        c"uniq_bloom_hits",
        c"docdir_loads",
        c"docdir_hits",
        c"docdir_bytes_read",
        c"semi_cache_hits",
        c"segcache_bytes",
        c"cache_bytes",
        c"segcache_evicted",
        c"segcache_refused",
        c"preagg_source_traversals",
        c"preagg_gran_reads",
        c"preagg_payload_cache_hits",
        c"preagg_cell_allocs",
        c"preagg_cell_borrows",
        c"preagg_fold_scratch_allocs",
        c"preagg_whole_part_folds",
        c"preagg_lookup_qual_parses",
        c"preagg_lookup_qual_hits",
        c"preagg_stored_opens",
        c"preagg_stored_reuses",
        c"preagg_shared_pass_hits",
        c"preagg_shared_dim_hits",
        c"preagg_shared_dist_hits",
        c"preagg_shared_comp_hits",
        c"preagg_cell_pass_evals",
        c"preagg_worker_reduced_cells",
        c"preagg_worker_reduced_groups",
        c"preagg_spine_probe_hits",
        c"preagg_spine_probe_misses",
        c"preagg_rank_sort_skips",
        c"preagg_soa_cells_decoded",
        c"preagg_rollup_priced",
        c"preagg_rollup_priced_pages",
    ];
    let mut counters = EXT_NAMES.into_iter().zip(ext).chain(rs_vals);
    counters.try_for_each(|(name, count)| rows.put([Value::Text(name), Value::count(count)]))?;
    Ok(Some(0))
}

const fn key_of(tid: CItemPointerData) -> u64 {
    ((tid.bi_hi as u64) << 32) | ((tid.bi_lo as u64) << 16) | tid.ip_posid as u64
}

unsafe extern "C" fn row_is_listed(
    keys: *mut c_void,
    tid: *mut CItemPointerData,
    _want_doc: bool,
    _doc: *mut *mut sift_abi::handles::Varlena,
) -> bool {
    // SAFETY: `search_listed` passes its sorted rows, and the search a row.
    let (keys, tid) = unsafe { (&*keys.cast::<Vec<u64>>(), *tid) };
    keys.binary_search(&key_of(tid)).is_ok()
}

/// Searches among the rows of a list, as a scan does that gets them from another index.
pub(super) fn bridge_search(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    let rows = ResultSet::begin(call)?;
    let args = host::bridge_args(call)?;
    let index = text_index::open_named(args.oid as u32, LockMode::ACCESS_SHARE)?;
    // SAFETY: the third argument is an array of `tid`.
    let tids = unsafe { hook_dispatch::array_tids(args.array) }?;
    in_context(c"sift bridge test", false, |cx| search_listed(&index, &args, &tids, cx, &rows))?;
    Ok(Some(0))
}

fn search_listed(
    index: &HostRel,
    args: &host::BridgeArgs<'_>,
    tids: &[CItemPointerData],
    cx: McxtRef<'_>,
    rows: &ResultSet<'_>,
) -> Result<(), SiftError> {
    let mut keys: Vec<u64> = tids.iter().copied().map(key_of).collect();
    let (mut state, mut query, mut plan, mut rank) =
        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: the index is open, and everything that is made here lives in `cx` until the end of the search.
    unsafe {
        let bridge = sift_tidbridge_create(cx.as_ptr(), (args.flags as usize) * 1024, SIFT_TBR_EXACT);
        keys.iter().for_each(|&key| sift_tidbridge_add_tid(bridge, key));
        sift_tidbridge_finalize(bridge);
        keys.sort_unstable();
        host_status!(sift_rs_r3_state_open_dir, index.as_ptr(), cx.as_ptr(), ptr::null(), &raw mut state)?;
        let found = (|| {
            host_status!(
                sift_rs_r3_state_query,
                state,
                args.query.as_ptr().cast(),
                args.query.len() as c_int,
                &raw mut query
            )?;
            let (one, none) = (&raw mut query, ptr::null());
            host_status!(sift_rs_r3_plan_bind, state, one, 1, SIFT_BIND_SCORE, none, ptr::null(), &raw mut plan)?;
            sift_plan_set_tidbridge(plan, bridge.cast());
            let listed = ptr::from_ref(&keys).cast_mut().cast();
            host_status!(sift_rs_r3_rank_begin, plan, args.limit, Some(row_is_listed), listed, &raw mut rank)?;
            let ranked = put_ranked(rank, args.limit, rows);
            sift_rs_r3_rank_end(rank);
            ranked
        })();
        sift_state_close(state);
        found
    }
}

/// # Safety
/// `rank` must be a search that has begun.
unsafe fn put_ranked(rank: *mut Ranker, limit: i64, rows: &ResultSet<'_>) -> Result<(), SiftError> {
    let (mut tid, mut score, mut found) = (CItemPointerData { bi_hi: 0, bi_lo: 0, ip_posid: 0 }, 0.0, false);
    let mut count = 0;
    while limit <= 0 || count < limit {
        // SAFETY: the caller's.
        unsafe { host_status!(sift_rs_r3_rank_next, rank, &raw mut tid, &raw mut score, &raw mut found) }?;
        if !found {
            break;
        }
        rows.put([Value::Tid(&tid), Value::Float4(score)])?;
        count += 1;
    }
    Ok(())
}
/* ---- Build memory sampling & fail_merge hooks (`bm25_test.c` section 3) ---- */
#[derive(Copy, Clone)]
struct MemWatchState {
    root: *mut sift_abi::HostPlannerInfo,
    tracker: *mut c_void,
    shared: *mut c_void,
    slot: i32,
    merges: i32,
}
impl Default for MemWatchState {
    fn default() -> Self {
        Self { root: ptr::null_mut(), tracker: ptr::null_mut(), shared: ptr::null_mut(), slot: -1, merges: 0 }
    }
}
thread_local! {
    static MEM_WATCH: RefCell<MemWatchState> = RefCell::new(MemWatchState::default());
}
pub(crate) fn mem_track_rs(shared: *mut c_void, slot: c_int) {
    MEM_WATCH.with(|m| {
        let mut st = m.borrow_mut();
        st.shared = shared;
        st.slot = slot;
    });
}
pub(crate) fn mem_clear_rs() {
    MEM_WATCH.with(|m| *m.borrow_mut() = MemWatchState::default());
}
pub(crate) fn mem_sample_rs() -> Result<(), SiftError> {
    let st = MEM_WATCH.with(|m| *m.borrow());
    hook_dispatch::sample(st.root.cast(), st.tracker, st.shared, i64::from(st.slot))?;
    Ok(())
}
pub(crate) fn mem_watch_rs(root: *mut sift_abi::HostPlannerInfo, tracker: *mut c_void) -> Result<(), SiftError> {
    MEM_WATCH.with(|m| {
        let mut st = m.borrow_mut();
        st.root = root;
        st.tracker = tracker;
        st.merges = 0;
    });
    host::watch_merge(root.cast());
    Ok(())
}
pub(crate) fn mem_watch_gone_rs(arg: *mut c_void) -> bool {
    MEM_WATCH.with(|m| {
        let mut st = m.borrow_mut();
        if st.root == arg.cast() {
            st.root = ptr::null_mut();
            st.tracker = ptr::null_mut();
            true
        } else {
            false
        }
    })
}
pub(crate) fn test_merge_term_rs(nterms: u32, df: u64) -> Result<(), SiftError> {
    if df >= 64 {
        mem_sample_rs()?;
    }
    if nterms != 3 {
        return Ok(());
    }
    let cfg = host::test_merge();
    if cfg.fail == 0 || !cfg.participant {
        return Ok(());
    }
    let hit = MEM_WATCH.with(|m| {
        let mut st = m.borrow_mut();
        st.merges += 1;
        i64::from(st.merges) == cfg.fail
    });
    if hit {
        host::cancel_merge()?;
    }
    Ok(())
}
