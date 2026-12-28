use sift_f2_compact::compact_exec::{
    AdoptDelRec, FilterRowOutcome, PlanParCompactionArgs, PlanWriteOutputsArgs,
    SinkFlushDueShouldFlushArgs, bits_dead, classify_filter_row, collect_set_bit_rows,
    compute_final_flush_levels, compute_granule_ends, group_par_join_buckets, keep_meanwhile_entry,
    keep_unsettled_entry, plan_par_compaction, plan_write_outputs, run_adopt_deletes,
    sink_flush_due_should_flush,
};
use sift_f2_compact::vac::orch::CleanStampCheck;
use sift_f2_compact::vac::orch::SIFT_MK_COMPACT_L2;
use sift_f2_compact::vac::orch::SIFT_MK_COMPACT_PART;
use sift_f2_compact::vac::orch::SIFT_MK_SLAB_FLUSH;
use sift_f2_compact::vac::orch::SIFT_MK_TAIL_SHRINK;
use sift_f2_compact::vac::orch::SIFT_MSTEP_BUSY;
use sift_f2_compact::vac::orch::SIFT_MSTEP_DEFERRED;
use sift_f2_compact::vac::orch::SIFT_MSTEP_DONE;
use sift_f2_compact::vac::orch::SIFT_MSTEP_MORE;
use sift_f2_compact::vac::orch::SIFT_SLAB_ABSENT;
use sift_f2_compact::vac::orch::SIFT_SLAB_DUE;
use sift_f2_compact::vac::orch::SIFT_SLAB_WAITING;
use sift_f2_compact::vac::orch::VacPartInfo;
use sift_f2_compact::vac::orch::eval_flush_note;
use sift_f2_compact::vac::orch::maint_job_of;
use sift_f2_compact::vac::orch::maint_later_of;
use sift_f2_compact::vac::orch::resolve_compact_policy;
use sift_f2_compact::vac::orch::{CleanStampMatchesArgs, clean_stamp_matches};
use sift_f2_compact::vac::orch::{VacTailRelocDecisionArgs, vac_tail_reloc_decision};
use sift_f2_compact::vac::request::AskedKey;
use sift_f2_compact::vac::request::INVALID_BLK;
use sift_f2_compact::vac::request::MaintReqQueue;
use sift_f2_compact::vac::request::SIFT_MK_SCOPE_REFRESH;
use sift_f2_compact::vac::request::SIFT_PART_FLAG_ALL_VISIBLE;
use sift_f2_compact::vac::request::SIFT_PART_FLAG_DV_SETTLED;
use sift_f2_compact::vac::request::SealPartSummary;
use sift_f2_compact::vac::request::VacSealHost;
use sift_f2_compact::vac::request::apply_settle_or_seal_parts;
use sift_f2_compact::vac::request::find_hopeless_light_groups;
use sift_f2_compact::vac::request::scan_unsealed_parts;
use sift_f2_compact::vac::request::select_settled_l0_indices;
use sift_f2_compact::vac::run_exec::merge_vac_run_step;
use sift_f2_compact::vac::run_exec::run_fold_high_cd;
use sift_f2_compact::vac::run_exec::run_hand_off;
use sift_f2_compact::vac::run_exec::scan_clean_maint_entries;
use sift_f2_compact::vac::run_exec::{EvalLookupCompactOwedArgs, eval_lookup_compact_owed};
use sift_host::SiftError;

#[test]
fn compact_exec_bits_filter_plan_par_and_adopt() {
    let words = [0b1010_0001u64, 0b10u64];
    assert!(bits_dead(Some(&words), 0));
    assert!(!bits_dead(Some(&words), 1));
    assert!(bits_dead(Some(&words), 5));
    assert!(bits_dead(Some(&words), 65));
    assert_eq!(collect_set_bit_rows(&words, 70), vec![0, 5, 7, 65]);

    assert!(keep_meanwhile_entry(None, 0, 100, 1));
    assert!(!keep_meanwhile_entry(Some(&words), 0, 100, 1));
    assert!(keep_unsettled_entry(Some(&words), None, 0, 100, 1));
    assert!(!keep_unsettled_entry(Some(&words), Some(&words), 0, 100, 1));

    let recs = [
        AdoptDelRec {
            tid: 11,
            xmax: 50,
            cmax: 1,
        },
        AdoptDelRec {
            tid: 22,
            xmax: 0,
            cmax: 0,
        },
    ];
    let mut applied = Vec::new();
    let ok = run_adopt_deletes(
        &recs,
        2,
        |k, rs, done| {
            let mut matched = false;
            for (i, r) in rs.iter().enumerate() {
                if !matched && ((k == 0 && r.tid == 11) || (k == 1 && r.tid == 22)) {
                    done[i] = true;
                    matched = true;
                }
            }
            Ok(matched)
        },
        |k| {
            applied.push(k);
            Ok(())
        },
    )
    .expect("ok");
    assert!(ok);
    assert_eq!(applied, vec![0, 1]);

    let amb = run_adopt_deletes(
        &recs,
        2,
        |_k, _rs, done| {
            done[0] = true;
            done[2] = true;
            Ok(true)
        },
        |_| Ok(()),
    )
    .expect("ok");
    assert!(!amb);

    assert_eq!(
        classify_filter_row(false, true, 10, 0),
        FilterRowOutcome::Drop {
            dead: true,
            aborted: false,
        }
    );
    assert_eq!(
        classify_filter_row(false, false, 2, 0),
        FilterRowOutcome::KeepAsIs
    );
    assert_eq!(
        classify_filter_row(false, false, 10, 4),
        FilterRowOutcome::Drop {
            dead: false,
            aborted: true,
        }
    );
    assert_eq!(
        classify_filter_row(true, true, 10, 1),
        FilterRowOutcome::KeepFreeze {
            mark_settled: false,
            strip_xid: true,
        }
    );
    assert_eq!(
        classify_filter_row(true, false, 10, 4),
        FilterRowOutcome::KeepFreeze {
            mark_settled: true,
            strip_xid: false,
        }
    );

    let wp = plan_write_outputs(PlanWriteOutputsArgs {
        levels: &[0, 1],
        nbytes: &[10_000, 200_000],
        nrows: &[100, 500],
        ndead: &[5, 0],
        has_remap: &[false, false],
        unsettled: &[false, false],
        action: 0,
        keep_level: false,
    });
    assert_eq!(wp.out_level, 2);
    assert_eq!(wp.dominant, 1);
    assert!(wp.any_dead);
    assert!(!wp.all_l2);

    let (single_out, lvls) = compute_final_flush_levels(&[100], &[0], false, true, 0, 2, true);
    assert!(single_out);
    assert_eq!(lvls, vec![2]);

    assert_eq!(compute_granule_ends(&[10, 25], 35), vec![10, 35]);

    assert!(sink_flush_due_should_flush(SinkFlushDueShouldFlushArgs {
        held: 1024,
        used: 2048,
        budget: 2048,
        least_held: 512,
        incoming: 0,
        nsort: 1,
        largest_rb_n: 100,
        granule_rows: 8192
    }));
    assert!(!sink_flush_due_should_flush(SinkFlushDueShouldFlushArgs {
        held: 100,
        used: 500,
        budget: 4096,
        least_held: 512,
        incoming: 0,
        nsort: 1,
        largest_rb_n: 100,
        granule_rows: 8192
    }));

    let par = plan_par_compaction(PlanParCompactionArgs {
        total_granules: 100,
        workers_req: 4,
        max_par_maint: 4,
        max_par_workers: 8,
        blocked: false,
        cut_splits: false,
        epoch_kind_is_none: true,
        max_alloc_size: 1 << 30,
        part_desc_size: 128,
        slot_hdr_offset: 312,
    });
    assert!(par.is_some());
    let buckets = group_par_join_buckets(
        &[100, 200, 300, 400],
        &[Some(1), Some(1), Some(1), Some(2)],
        true,
    );
    assert_eq!(buckets, vec![vec![0, 1, 2]]);
}

struct MockSealHost {
    sealed_ok: Vec<bool>,
    dv_due: Vec<bool>,
    seal_due: Vec<bool>,
    marked: Vec<usize>,
    recorded: Vec<usize>,
    settled: Vec<usize>,
}

impl VacSealHost for MockSealHost {
    fn try_seal_part(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        Ok(self.sealed_ok[part_idx])
    }
    fn dv_refresh_and_settle_due(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        Ok(self.dv_due[part_idx])
    }
    fn dv_settle_part(&mut self, part_idx: usize) -> Result<(), SiftError> {
        self.settled.push(part_idx);
        Ok(())
    }
    fn seal_due(&mut self, part_idx: usize) -> Result<bool, SiftError> {
        Ok(self.seal_due[part_idx])
    }
    fn mark_all_visible(&mut self, part_idx: usize) {
        self.marked.push(part_idx);
    }
    fn record_update(&mut self, part_idx: usize) {
        self.recorded.push(part_idx);
    }
}

#[test]
fn vac_request_queue_seal_and_plan_helpers() {
    let mut q = MaintReqQueue::new();
    let k1 = AskedKey {
        rel: 10,
        kind: SIFT_MK_COMPACT_PART,
        part_id: 1,
    };
    let k2 = AskedKey {
        rel: 10,
        kind: SIFT_MK_SCOPE_REFRESH,
        part_id: 0,
    };
    assert!(q.insert_or_merge(k1, 1, vec![1, 2], |a, b| a[0] |= b[0]));
    assert!(!q.insert_or_merge(k1, 1, vec![4, 2], |a, b| a[0] |= b[0]));
    assert!(q.insert_or_merge(k2, 1, vec![9], |_, _| {}));
    assert_eq!(q.count_asked(10, SIFT_MK_COMPACT_PART), 1);
    assert_eq!(q.count_asked(10, SIFT_MK_SCOPE_REFRESH), -1);

    q.clear_rel(10);
    assert_eq!(q.count_asked(10, SIFT_MK_COMPACT_PART), 0);
    assert_eq!(q.count_asked(10, SIFT_MK_SCOPE_REFRESH), -1);
    let drained = q.drain_all();
    assert_eq!(drained.len(), 1);
    assert!(q.is_empty());

    let parts = [
        SealPartSummary {
            part_gen: 1,
            header_blk: 10,
            dv_blk: INVALID_BLK,
            flags: 0,
        },
        SealPartSummary {
            part_gen: 2,
            header_blk: 20,
            dv_blk: 30,
            flags: SIFT_PART_FLAG_ALL_VISIBLE as u16,
        },
        SealPartSummary {
            part_gen: 3,
            header_blk: 40,
            dv_blk: 50,
            flags: (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_DV_SETTLED) as u16,
        },
    ];
    let mut host = MockSealHost {
        sealed_ok: vec![true, false, false],
        dv_due: vec![false, true, false],
        seal_due: vec![true, false, false],
        marked: vec![],
        recorded: vec![],
        settled: vec![],
    };
    let scan = scan_unsealed_parts(&mut host, &parts).expect("scan");
    assert!(scan.needs_commit);
    assert_eq!(scan.sealable, vec![(1, 10)]);
    let nupd =
        apply_settle_or_seal_parts(&mut host, &parts, true, &[], true, false, &scan.sealable)
            .expect("apply");
    assert_eq!(nupd, 2);
    assert_eq!(host.marked, vec![0]);
    assert_eq!(host.recorded, vec![0, 1]);

    let (l0_sel, l0_ok) = select_settled_l0_indices(
        &[0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        &[true, true, true, true, true, true, true, true, false, true],
        8,
    )
    .expect("settled");
    assert!(l0_ok);
    assert_eq!(l0_sel, vec![0, 1, 2, 3, 4, 5, 6, 7, 9]);
    let hopeless =
        find_hopeless_light_groups(2, 0, &[(true, 1, 10), (false, 1, 20)], &[(10, true)]);
    assert_eq!(hopeless.len(), 2);
}

#[test]
fn vac_orch_and_run_exec_decisions() {
    assert_eq!(
        maint_later_of(SIFT_MSTEP_DONE, SIFT_MSTEP_MORE),
        SIFT_MSTEP_MORE
    );
    assert_eq!(
        maint_later_of(SIFT_MSTEP_DEFERRED, SIFT_MSTEP_BUSY),
        SIFT_MSTEP_BUSY
    );
    assert_ne!(
        maint_job_of(SIFT_MK_SLAB_FLUSH),
        maint_job_of(SIFT_MK_TAIL_SHRINK)
    );
    assert_eq!(
        maint_job_of(SIFT_MK_COMPACT_PART),
        maint_job_of(SIFT_MK_COMPACT_L2)
    );

    let (l0, scale) = resolve_compact_policy(0, -1.0, 20, 10);
    assert_eq!(l0, 0);
    assert!((scale - 0.20).abs() < 1e-9);

    let chk = CleanStampCheck {
        manifest_version: 5,
        next_gen: 10,
        scope_dir_gen: 1,
        tier_dir_gen: 2,
        state_flags: 0,
        npartitions: 1,
        high_water: 100,
        total_dead: 0,
        jrnl_blk: INVALID_BLK,
        failures_consec: 0,
        nblocks: 100,
        quarantine_blocks: 0,
        struct_pending_blocks: 0,
        meta_free: 0,
        reusable_blocks: 0,
        cut_at: 0,
    };
    assert!(clean_stamp_matches(CleanStampMatchesArgs {
        live: &chk,
        clean_manifest_version: 5,
        clean_next_gen: 10,
        clean_scope_dir_gen: 1,
        clean_tier_dir_gen: 2,
        clean_state_flags: 0,
        clean_npartitions: 1,
        clean_high_water: 100,
        clean_meta_free: 0,
        clean_reusable_blocks: 0,
        clean_hot_cut: 0,
        clean_has_hot_parts: false,
        invalid_blk: INVALID_BLK
    }));

    let (reloc, _skip_cur) = vac_tail_reloc_decision(VacTailRelocDecisionArgs {
        mode: 1,
        quarantine_released: true,
        reclaimed_before: 0,
        reusable: 200,
        high_water: 1000,
        tuples_removed: 0.0,
        meta_before_dead: 0,
        cd_written: 0,
        written: 0,
        has_l0_count_flag: false,
        total_l0: 0,
    });
    assert!(reloc);

    let dec = eval_flush_note(2, 4, 2);
    assert!(dec.request_settle);
    let _ = (SIFT_SLAB_WAITING, SIFT_SLAB_DUE);

    let entries = [VacPartInfo {
        part_id: 1,
        l0_slab_blk: INVALID_BLK,
        pend_del_blk: INVALID_BLK,
        l0_count: 0,
        total_dead: 0,
        flags: 0,
        ..Default::default()
    }];
    assert_eq!(
        scan_clean_maint_entries(&entries, INVALID_BLK, 1),
        Some(false)
    );
    assert_eq!(
        merge_vac_run_step(SIFT_MSTEP_DONE, SIFT_MSTEP_DEFERRED),
        SIFT_MSTEP_DEFERRED
    );
    assert!(eval_lookup_compact_owed(EvalLookupCompactOwedArgs {
        has_preagg: true,
        has_list_lookup: true,
        snapshot_blocked: true,
        is_autovac: false,
        is_par_worker: false,
        mode_is_cleanup: false,
        vac_par_workers: 0,
        in_par_mode: false,
        uses_local_bufs: false,
        max_par_workers: 0,
        max_par_maint_workers: 0
    }));

    let mut written = 0u64;
    let mut progress = false;
    let step = run_fold_high_cd(
        2,
        10_000,
        false,
        &mut written,
        &mut progress,
        || Ok(false),
        |_, p| {
            *p = true;
            Ok((true, 4096))
        },
        || Ok((0, false)),
        || Ok(false),
    )
    .expect("fold");
    assert_eq!(step, SIFT_MSTEP_DONE);
    assert!(progress);
    assert_eq!(written, 8192);

    let handed = run_hand_off(
        &entries,
        false,
        |_, _| Ok((0, false)),
        |_| Ok(SIFT_SLAB_ABSENT),
        |_| Ok(true),
        |_| Ok(false),
        |_| Ok(true),
        |_| Ok(()),
        || Ok(true),
    )
    .expect("hand off");
    assert!(handed);
}
