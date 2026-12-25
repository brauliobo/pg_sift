#![allow(clippy::unwrap_used, clippy::expect_used)]
use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_f1_store::enc::{
    SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_DEAD, SIFT_TBL_REC_OVF, SIFT_TBL_REC_SPEC,
};
use sift_f1_store::wire::SiftPageType;
use sift_table_f1::relcache::{
    F1AutoDefragTickInput, F1AutoDefragWatermark, F1CopyKeepAction, F1ParImageQueue, F1RelCache,
    F1WorkerIdleState, SIFT_TBL_DEL_DELETED, SIFT_TBL_DEL_NONE, SIFT_TBL_DEL_SELF,
    SIFT_TBL_DEL_UPDATED, classify_copy_row, eval_auto_defrag_tick, find_page_rec_offset,
    find_wbuf_for_vblock, mark_live_gens, match_wbuf_gens, pass_found_work, plan_append_rec,
    plan_overflow_write, vac_runs_room, vers_offmask_rank,
};

#[test]
fn relcache_amcache_invalidation_retirement_and_lru_eviction() {
    let mut cache: F1RelCache<u64, u64> = F1RelCache::new();
    assert!(cache.is_empty());

    // Cold lookup misses, then install populates cache.
    assert_eq!(cache.lookup_or_retire(10, 100, false, 1), None);
    cache.install(10, 100, 1, 0xA0, 0xC0);
    cache.install(20, 200, 2, 0xA1, 0xC1);
    assert_eq!(cache.len(), 2);

    // Hot hit with valid rd_amcache and matching relnumber updates tick.
    assert_eq!(cache.lookup_or_retire(10, 100, true, 5), Some(0xA0));

    // rd_amcache cleared -> retires old context and forces re-install.
    assert_eq!(cache.lookup_or_retire(10, 100, false, 6), None);
    assert_eq!(cache.retired_len(), 1);
    cache.install(10, 100, 6, 0xA2, 0xC2);

    // Relnumber change (e.g. VACUUM FULL / TRUNCATE rewrite) -> retires old context.
    assert_eq!(cache.lookup_or_retire(10, 101, true, 7), None);
    assert_eq!(cache.retired_len(), 2);
    cache.install(10, 101, 7, 0xA3, 0xC3);

    // Mark rel 20 invalid -> stays until xact_end (or next lookup).
    assert!(cache.mark_invalid(20));

    // LRU eviction skips ticks used in current xact (>= 5).
    assert_eq!(cache.oldest_evictable_tick(|t| t >= 5), 2);
    assert_eq!(cache.evict_oldest(|t| t >= 5), Some(0xC1));
    assert_eq!(cache.oldest_evictable_tick(|t| t >= 5), u64::MAX);
    assert_eq!(cache.evict_oldest(|t| t >= 5), None);

    // Transaction end drains retired contexts (0xC0, 0xC2) and keeps live state (0xA3).
    let plan = cache.on_xact_end();
    assert_eq!(plan.delete_cxts, vec![0xC0, 0xC2]);
    assert_eq!(plan.keep_states, vec![0xA3]);
    assert_eq!(cache.retired_len(), 0);

    // Backend exit drains remaining live context.
    let exit_cxts = cache.drain_all_on_exit();
    assert_eq!(exit_cxts, vec![0xC3]);
    assert!(cache.is_empty());
}

#[test]
fn par_image_queue_preserves_order_and_clears() {
    let mut q: F1ParImageQueue<u64> = F1ParImageQueue::new();
    q.push(1, 100);
    q.push(2, 200);
    q.push(1, 101);
    assert_eq!(q.len(), 3);
    assert_eq!(q.take(1), Some(100));
    assert_eq!(q.take(1), Some(101));
    assert_eq!(q.take(1), None);
    assert_eq!(q.take(2), Some(200));
    q.push(3, 300);
    q.clear();
    assert!(q.is_empty());
}

fn make_wbuf_page(gen_id: u64, nrows: u16, flags: u16, slot1: u16, inline_len: u16) -> Vec<u8> {
    let mut pg = vec![0u8; SIFT_RS_BLCKSZ];
    let special = (SIFT_RS_BLCKSZ - 16) as u16;
    pg[14..16].copy_from_slice(&special.to_le_bytes());
    pg[16..18].copy_from_slice(&special.to_le_bytes());
    pg[special as usize..special as usize + 2]
        .copy_from_slice(&(SiftPageType::WbufData as u16).to_le_bytes());
    pg[special as usize + 8..special as usize + 16].copy_from_slice(&gen_id.to_le_bytes());
    let data = &mut pg[24..special as usize];
    data[4..6].copy_from_slice(&nrows.to_le_bytes());
    data[6..8].copy_from_slice(&flags.to_le_bytes());
    if slot1 != 0 {
        data[16..18].copy_from_slice(&slot1.to_le_bytes());
        let s = slot1 as usize;
        if s + 16 <= data.len() {
            data[s + 14..s + 16].copy_from_slice(&inline_len.to_le_bytes());
        }
    }
    pg
}

#[test]
fn page_rec_offset_validates_bounds_alignment_and_flags() {
    let valid = make_wbuf_page(42, 1, 0, 600, 32);
    assert_eq!(find_page_rec_offset(&valid, 42, 1).unwrap(), Some(24 + 600));
    assert_eq!(find_page_rec_offset(&valid, 99, 1).unwrap(), None);
    assert_eq!(find_page_rec_offset(&valid, 42, 2).unwrap(), None);

    let ovf = make_wbuf_page(42, 1, SIFT_TBL_PAGE_OVFDATA, 600, 32);
    assert_eq!(find_page_rec_offset(&ovf, 42, 1).unwrap(), None);

    let misaligned = make_wbuf_page(42, 1, 0, 602, 32);
    assert!(find_page_rec_offset(&misaligned, 42, 1).is_err());

    let past_end = make_wbuf_page(42, 1, 0, 600, 8000);
    assert!(find_page_rec_offset(&past_end, 42, 1).is_err());

    let too_many = make_wbuf_page(42, 400, 0, 600, 32);
    assert!(find_page_rec_offset(&too_many, 42, 350).is_err());
}

#[test]
fn vers_rank_wbuf_matching_and_append_overflow_planners() {
    let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
    offmask[0] = (1u64 << 0) | (1u64 << 5); // offsets 1 and 6
    offmask[1] = 1u64 << 2; // offset 67
    assert_eq!(vers_offmask_rank(&offmask, 10, 0), None);
    assert_eq!(vers_offmask_rank(&offmask, 10, 1), Some(10));
    assert_eq!(vers_offmask_rank(&offmask, 10, 2), None);
    assert_eq!(vers_offmask_rank(&offmask, 10, 6), Some(11));
    assert_eq!(vers_offmask_rank(&offmask, 10, 67), Some(12));

    assert_eq!(
        match_wbuf_gens(&[10, 20, 30], &[30, 99, 10]),
        vec![2, -1, 0]
    );
    assert_eq!(mark_live_gens(&[1, 2], &[2, 3], &[1, 4, 3]), vec![1, 0, 1]);
    assert_eq!(find_wbuf_for_vblock(&[0, 64], &[32, 32], 70), Some(1));
    assert_eq!(find_wbuf_for_vblock(&[0, 64], &[32, 32], 40), None);

    let ovf_small = plan_overflow_write(15_000, 7552, 8);
    assert_eq!(ovf_small.npg, 2);
    assert!(!ovf_small.wide);

    let ovf_wide = plan_overflow_write(80_000, 7552, 8);
    assert_eq!(ovf_wide.npg, 11);
    assert!(ovf_wide.wide);

    let inline_rec = plan_append_rec(100, 7);
    assert_eq!(inline_rec.flags, SIFT_TBL_REC_SPEC);
    assert_eq!(inline_rec.inline_len, 100);
    assert_eq!(inline_rec.need, 128);

    let ovf_rec = plan_append_rec(6000, 0);
    assert_eq!(ovf_rec.flags, SIFT_TBL_REC_OVF);
    assert_eq!(ovf_rec.inline_len, 0);
    assert_eq!(ovf_rec.need, 24);
}

#[test]
fn vacuum_copy_auto_defrag_and_worker_idle_state() {
    assert_eq!(vac_runs_room(10, 5, 2, 1000, 6, 16), 54);
    assert_eq!(vac_runs_room(200, 0, 0, 1000, 6, 16), 0);

    assert_eq!(
        classify_copy_row(SIFT_TBL_REC_DEAD, false, false, SIFT_TBL_DEL_NONE, false),
        F1CopyKeepAction::Vacuumed
    );
    assert_eq!(
        classify_copy_row(0, true, true, SIFT_TBL_DEL_NONE, false),
        F1CopyKeepAction::Vacuumed
    );
    assert_eq!(
        classify_copy_row(0, true, false, SIFT_TBL_DEL_DELETED, true),
        F1CopyKeepAction::Vacuumed
    );
    assert_eq!(
        classify_copy_row(0, true, false, SIFT_TBL_DEL_UPDATED, false),
        F1CopyKeepAction::RecentlyDead
    );
    assert_eq!(
        classify_copy_row(0, true, false, SIFT_TBL_DEL_SELF, false),
        F1CopyKeepAction::RecentlyDead
    );
    assert_eq!(
        classify_copy_row(0, true, false, SIFT_TBL_DEL_NONE, false),
        F1CopyKeepAction::Keep
    );

    let wm0 = F1AutoDefragWatermark {
        defrag_tombs: 50,
        defrag_scans: 0,
        defrag_free: 100,
        defrag_vblock: 500,
    };
    let out = eval_auto_defrag_tick(
        wm0,
        F1AutoDefragTickInput {
            next_vblock: 500,
            entries: 120,
            tombs: 120,
            scans: 10,
            nblocks: 1000,
            free_blocks: 300,
            free_pct: 20,
            tomb_pressure: true,
            dead_over: false,
            space_worth: true,
        },
    );
    assert!(out.dead_wanted);
    assert!(out.space_wanted);
    assert!(out.request_maint);
    assert_eq!(out.watermark.defrag_tombs, 50);
    assert_eq!(out.watermark.defrag_free, 100);

    assert!(pass_found_work(1, 0, false, 100, 100, false));
    assert!(pass_found_work(0, 0, false, 100, 90, false));
    assert!(!pass_found_work(0, 0, false, 100, 100, false));

    let idle = F1WorkerIdleState::new(true, false);
    assert!(!idle.should_continue());
    let mut active = F1WorkerIdleState::new(true, true);
    assert!(active.should_continue());
    active.record_pass(false);
    active.record_pass(false);
    assert!(active.should_continue());
    active.record_pass(true);
    assert_eq!(active.idle, 0);
}
