#[cfg(feature = "testing")]
use super::COL_CSTR;
use super::maint::open_buffer_due;
use super::wbuf::wbuf_seal;
use super::wbuf_open::wbuf_summary;
use super::{
    COL_BOOL, COL_F32, COL_I32, COL_I64, COL_RAW, hook_dispatch, host, pg_emit_row, pg_result_row,
};
use crate::consts::{SIFT_BIND_SCORE, SIFT_SEG_WBUF_OPEN, SIFT_TBR_EXACT};
use crate::dispatch::io::pg_dir_segs;
use crate::dispatch::{
    pg_check_interrupts, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_pfree,
};
use crate::eval::{
    sift_plan_set_tidbridge, sift_rs_r3_plan_bind, sift_rs_r3_state_open_dir,
    sift_rs_r3_state_query, sift_state_close,
};
use crate::guard::opt_slice;
use crate::planner_maintenance::{maintenance, write_buffer};
use crate::posblk::{sift_posblk_get, sift_posblk_open};
use crate::posblk_api::{sift_posblk_leb, sift_posblk_put};
use crate::rank::sift_rs_r3_rank_end;
use crate::rank_bounds::sift_rs_r3_rank_begin;
use crate::rank_search::sift_rs_r3_rank_next;
use crate::{SIFT_POS_EVERY, SiftPosBlk, SiftPosBytes};
#[cfg(feature = "testing")]
use core::cell::RefCell;
#[cfg(feature = "testing")]
use core::ffi::CStr;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_core::sys::root::tidbridge::{sift_tidbridge_add_tid, sift_tidbridge_create};
use sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_finalize;
struct Xoshiro {
    s: u64,
}
impl Xoshiro {
    fn new(seed: u64) -> Self {
        Self {
            s: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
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
pub(crate) fn sql_test_posblk(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let args = host::position_args(fcinfo);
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
            let mut blk = SiftPosBytes {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
                mcxt,
            };
            let mut back = SiftPosBytes {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
                mcxt,
            };
            sift_posblk_put(rec.as_ptr(), rec.len(), k as u32, &raw mut blk);
            let mut buf = vec![0u8; blk.len + 8];
            sift_pg_base::guard::copy_opt(blk.data, buf.as_mut_ptr(), blk.len);
            let mut same = true;
            let leb_ok = sift_posblk_leb(
                buf.as_ptr(),
                blk.len as u32,
                k as u32,
                &raw mut back,
                lend.as_mut_ptr(),
            );
            let back_slice = opt_slice(back.data, back.len);
            if !leb_ok
                || back.len != rec.len()
                || back_slice != rec.as_slice()
                || lend[k - 1] != back.len
            {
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
                    let _ = sift_posblk_leb(
                        dmg.as_ptr(),
                        blk.len as u32,
                        k as u32,
                        &raw mut back,
                        lend.as_mut_ptr(),
                    );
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
        *out = bad as u64;
        Ok(())
    }
}
/* ---- Read stats, wbuf test hooks, bridge test, build mem_sample (`bm25_test.c`) ---- */
pub(crate) fn sql_test_bm25_wbuf_seal(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    let r = host::test_index(fcinfo, true)?;
    let index = r;
    let sealed = wbuf_seal(index, true);
    let _ = write_buffer::close_index(index, true);
    unsafe { *out = u64::from(sealed? != 0) };
    Ok(())
}
pub(crate) fn sql_test_wbuf_reads(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    let r = host::test_index(fcinfo, false)?;
    let index = r;
    let snap = maintenance::read_dir(index)?.snap;
    let mut nsegs: c_int = 0;
    let segs = unsafe { opt_slice(pg_dir_segs(snap, &mut nsegs), nsegs.max(0) as usize) }.to_vec();
    let res = (|| -> Result<u64, SiftError> {
        let mut decoded = 0u64;
        let mut ndocs_out = 0u64;
        let mut fmt = 0i32;
        for e in &segs {
            if e.kind == SIFT_SEG_WBUF_OPEN {
                let (nd, _, _) = wbuf_summary(index, e)?;
                decoded = host::decoded(index, snap, e.seg_gen);
                ndocs_out = nd;
                fmt = i32::from(e.format);
            }
        }
        let due = open_buffer_due(index, true)?;
        const SQL_TEST_WBUF_READS_KINDS: [u8; 4] = [COL_I64, COL_I64, COL_BOOL, COL_I32];
        pg_result_row(
            fcinfo,
            &SQL_TEST_WBUF_READS_KINDS,
            &[decoded, ndocs_out, u64::from(due), fmt as u64],
            &[false; 4],
        )
    })();
    let _ = write_buffer::close_index(index, false);
    unsafe { *out = res? };
    Ok(())
}
pub(crate) fn sql_test_read_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        let reset = host::bool_arg(fcinfo);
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
        let mut ext = [0u64; 59];
        hook_dispatch::stats(fcinfo, ext.as_mut_ptr().cast(), reset)?;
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
        const SQL_TEST_READ_STATS_KINDS: [u8; 2] = [COL_CSTR, COL_I64];
        for (i, name) in EXT_NAMES.iter().enumerate() {
            pg_emit_row(
                fcinfo,
                &SQL_TEST_READ_STATS_KINDS,
                &[name.as_ptr() as usize as u64, ext[i]],
                &[false; 2],
            )?;
        }
        for (k, v) in rs_vals {
            pg_emit_row(
                fcinfo,
                &SQL_TEST_READ_STATS_KINDS,
                &[k.as_ptr() as usize as u64, v],
                &[false; 2],
            )?;
        }
        Ok(())
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = fcinfo;
        Ok(())
    }
}
unsafe extern "C" fn bridge_vis_cb(
    arg: *mut c_void,
    tid: *mut CItemPointerData,
    _want_doc: bool,
    _doc: *mut *mut sift_abi::handles::Varlena,
) -> bool {
    let (keys, t) = unsafe { (&*arg.cast::<Vec<u64>>(), *tid) };
    let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
    let key = (u64::from(blk) << 16) | u64::from(t.ip_posid);
    keys.binary_search(&key).is_ok()
}
pub(crate) fn sql_test_bridge_search(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let r = hook_dispatch::bridge(fcinfo)?;
    let index = r.index;
    let q_ptr = r.query.cast::<c_char>();
    let q_len = r.len as c_int;
    let tids = unsafe {
        {
            let ptr: *const CItemPointerData = r.tids.cast();
            opt_slice(ptr, r.count.max(0) as usize)
        }
    };
    let k = r.limit;
    let bud = (r.flags as usize) * 1024;
    let mut keys: Vec<u64> = tids
        .iter()
        .map(|t| {
            let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
            (u64::from(blk) << 16) | u64::from(t.ip_posid)
        })
        .collect();
    let cur = unsafe { pg_mcxt_current() };
    let mut cx = ptr::null_mut();
    unsafe {
        host_status!(
            pg_mcxt_create,
            cur,
            c"sift bridge test".as_ptr(),
            false,
            &raw mut cx
        )
    }?;
    let outer = unsafe { pg_mcxt_current() };
    let res = (|| -> Result<(), SiftError> {
        let _mcxt = unsafe { crate::dispatch::PgMcxtGuard::switch(cx) };
        let br = unsafe { sift_tidbridge_create(cx, bud, SIFT_TBR_EXACT) };
        for &key in &keys {
            unsafe { sift_tidbridge_add_tid(br, key) };
        }
        unsafe { sift_tidbridge_finalize(br) };
        keys.sort_unstable();
        let mut st = ptr::null_mut();
        unsafe {
            host_status!(
                sift_rs_r3_state_open_dir,
                index,
                cx,
                ptr::null(),
                &raw mut st
            )
        }?;
        let mut qy = ptr::null_mut();
        let sr = (|| -> Result<(), SiftError> {
            unsafe { host_status!(sift_rs_r3_state_query, st, q_ptr, q_len, &raw mut qy) }?;
            let mut pl = ptr::null_mut();
            sift_pg_base::guard::call_host(|eb| unsafe {
                sift_rs_r3_plan_bind(
                    st,
                    &raw mut qy,
                    1,
                    SIFT_BIND_SCORE,
                    ptr::null(),
                    ptr::null(),
                    &raw mut pl,
                    eb,
                )
            })?;
            unsafe { sift_plan_set_tidbridge(pl, br.cast()) };
            let mut rk = ptr::null_mut();
            unsafe {
                host_status!(
                    sift_rs_r3_rank_begin,
                    pl,
                    k,
                    Some(bridge_vis_cb),
                    crate::host::ffi_input(&raw const keys),
                    &raw mut rk
                )
            }?;
            let rr = (|| -> Result<(), SiftError> {
                let mut nret = 0i64;
                let mut tid = CItemPointerData {
                    bi_hi: 0,
                    bi_lo: 0,
                    ip_posid: 0,
                };
                let mut sc = 0.0f32;
                const SQL_TEST_BRIDGE_SEARCH_KINDS: [u8; 2] = [COL_RAW, COL_F32];
                loop {
                    if k > 0 && nret >= k {
                        break;
                    }
                    let mut ok = false;
                    unsafe {
                        host_status!(
                            sift_rs_r3_rank_next,
                            rk,
                            &raw mut tid,
                            &raw mut sc,
                            &raw mut ok
                        )
                    }?;
                    if !ok {
                        break;
                    }
                    nret += 1;
                    let er = {
                        let _outer = unsafe { crate::dispatch::PgMcxtGuard::switch(outer) };
                        pg_emit_row(
                            fcinfo,
                            &SQL_TEST_BRIDGE_SEARCH_KINDS,
                            &[(&raw const tid) as usize as u64, u64::from(sc.to_bits())],
                            &[false; 2],
                        )
                    };
                    er?;
                }
                Ok(())
            })();
            unsafe { sift_rs_r3_rank_end(rk) };
            rr
        })();
        unsafe { sift_state_close(st) };
        sr
    })();
    unsafe {
        pg_mcxt_delete(cx);
    }
    let _ = write_buffer::close_index(index, false);
    res
}
/* ---- Build memory sampling & fail_merge hooks (`bm25_test.c` section 3) ---- */
#[cfg(feature = "testing")]
#[derive(Copy, Clone)]
struct MemWatchState {
    root: *mut sift_abi::HostPlannerInfo,
    tracker: *mut c_void,
    shared: *mut c_void,
    slot: i32,
    merges: i32,
}
#[cfg(feature = "testing")]
impl Default for MemWatchState {
    fn default() -> Self {
        Self {
            root: ptr::null_mut(),
            tracker: ptr::null_mut(),
            shared: ptr::null_mut(),
            slot: -1,
            merges: 0,
        }
    }
}
#[cfg(feature = "testing")]
thread_local! {
    static MEM_WATCH: RefCell<MemWatchState> = RefCell::new(MemWatchState::default());
}
#[cfg(feature = "testing")]
pub(crate) fn mem_track_rs(shared: *mut c_void, slot: c_int) {
    MEM_WATCH.with(|m| {
        let mut st = m.borrow_mut();
        st.shared = shared;
        st.slot = slot;
    });
}
#[cfg(feature = "testing")]
pub(crate) fn mem_clear_rs() {
    MEM_WATCH.with(|m| *m.borrow_mut() = MemWatchState::default());
}
#[cfg(feature = "testing")]
pub(crate) fn mem_sample_rs() -> Result<(), SiftError> {
    let st = MEM_WATCH.with(|m| *m.borrow());
    hook_dispatch::sample(st.root.cast(), st.tracker, st.shared, i64::from(st.slot))?;
    Ok(())
}
#[cfg(feature = "testing")]
pub(crate) fn mem_watch_rs(
    root: *mut sift_abi::HostPlannerInfo,
    tracker: *mut c_void,
) -> Result<(), SiftError> {
    MEM_WATCH.with(|m| {
        let mut st = m.borrow_mut();
        st.root = root;
        st.tracker = tracker;
        st.merges = 0;
    });
    host::watch_merge(root.cast());
    Ok(())
}
#[cfg(feature = "testing")]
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
#[cfg(feature = "testing")]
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
