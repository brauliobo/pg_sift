//! Integration & behavioral tests for `sift-gpu`:
//! - `vexpr -> VkOp` & `FilterClause` bytecode emission
//! - Fitted CPU vs GPU cost arbitration
//! - 8-slot 4 MiB DSM `SiftGpuShm` protocol + cancellation handshake
//! - `SiftVkKey` LRU cache, dead-row bitmaps, part/granule eligibility, zstd host unwrap
//! - `SIFT_VK_PARTIAL` CPU continuation and graceful failure fallback
//! - Feature-gated `#[cfg(feature = "vulkan")]` vs default stub behavior

use std::collections::BTreeMap;
use std::sync::Arc;

use sift_agg_vexpr::{VecOpCode, VexprNode, VopFlags, compile_vexpr};
use sift_gpu::{
    DeadRowMask, GPU_WRAP_NONE, GPU_WRAP_ZSTD, GpuAggValue, GpuChunkCache, GpuCostInput,
    GpuCpuFallbackReason, GpuEmitter, GpuExecOutcome, GpuGucConfig, GpuMode, GpuNoticeState,
    GpuRouteDecision, GpuSlotState, GpuVisClass, SIFT_GPU_SLOTS, SIFT_VK_NONE8, SIFT_VK_SHARED_ANY,
    SiftGpuShm, SoftwareVkBackend, VkAggKind, VkAggSpec, VkChunk, VkGranule, VkJob, VkMode,
    VkOpCode, VkStatus, VkValType, arbitrate_gpu, execute_gpu_job_with_fallback, gpu_cost_cpu_ms,
    gpu_cost_gpu_ms, sift_gpu_chunk_key, sift_gpu_granule_eligible, sift_gpu_part_eligible,
    unwrap_gpu_chunk_blob_with, vk_job_is_fast,
};
use sift_host::SiftError;
use sift_vec::{FilterClause, FilterPred, InSet, PredOp, VecTag};

#[test]
fn vexpr_and_filter_emit_to_vk_ops() -> Result<(), SiftError> {
    // (col0 + 10) * col1
    let ast = VexprNode::Binary {
        op: VecOpCode::Mul,
        lhs: Box::new(VexprNode::Binary {
            op: VecOpCode::Add,
            lhs: Box::new(VexprNode::Col {
                col_idx: 0,
                ty: VecTag::I64,
                scale: 0,
                flags: VopFlags::NONE,
            }),
            rhs: Box::new(VexprNode::ConstI64(10)),
            ty: VecTag::I64,
            scale: 0,
            flags: VopFlags::NONE,
        }),
        rhs: Box::new(VexprNode::Col {
            col_idx: 1,
            ty: VecTag::I64,
            scale: 0,
            flags: VopFlags::NONE,
        }),
        ty: VecTag::I64,
        scale: 0,
        flags: VopFlags::NONE,
    };
    let prog = compile_vexpr(&ast)?;
    let mut emitter = GpuEmitter::new();
    let out_reg = emitter
        .emit_vexpr(&prog)
        .map_err(|e| SiftError::InvalidParam {
            msg: format!("emit failed: {e:?}"),
        })?;
    assert!(
        emitter
            .ops
            .iter()
            .any(|o| o.opcode_raw() == VkOpCode::Add as u32)
    );
    assert!(
        emitter
            .ops
            .iter()
            .any(|o| o.opcode_raw() == VkOpCode::Mul as u32)
    );

    let clause = FilterClause::new(vec![
        FilterPred::cmp_i64(0, PredOp::Ge, 5),
        FilterPred::in_set(1, InSet::from_i64(&[2, 4, 6], false)),
    ]);
    let where_slot = emitter
        .emit_filter_clause(&clause)
        .map_err(|e| SiftError::InvalidParam {
            msg: format!("filter emit failed: {e:?}"),
        })?;
    assert_ne!(where_slot, SIFT_VK_NONE8);
    assert_eq!(emitter.pool.len(), 6); // 3 i64 values * 2 u32 words

    let mut job = VkJob {
        mode: VkMode::Ungrouped,
        ..VkJob::default()
    };
    emitter
        .apply_to_job(
            &mut job,
            where_slot,
            &[],
            &[
                VkAggSpec {
                    kind: VkAggKind::CountStar,
                    vreg: SIFT_VK_NONE8,
                    freg: SIFT_VK_NONE8,
                },
                VkAggSpec {
                    kind: VkAggKind::SumI,
                    vreg: out_reg,
                    freg: SIFT_VK_NONE8,
                },
            ],
        )
        .map_err(|e| SiftError::InvalidParam {
            msg: format!("apply failed: {e:?}"),
        })?;

    // Run emitted program on SoftwareVkBackend and check exact answer.
    let col0 = vec![2i64, 5, 10, 20];
    let col1 = vec![2i64, 2, 3, 4];
    // Passing rows: r=1 (col0=5>=5, col1=2 in {2,4,6} -> (5+10)*2=30), r=3 (col0=20, col1=4 -> (20+10)*4=120)
    job.granules.push(VkGranule {
        id: 0,
        nrows: 4,
        dead: None,
        cols: vec![
            Some(VkChunk {
                key: sift_gpu_chunk_key(1, 2, 3, 1, 1, 0, 0),
                decoded_vals: Some(Arc::from(col0)),
                ..VkChunk::default()
            }),
            Some(VkChunk {
                key: sift_gpu_chunk_key(1, 2, 3, 1, 1, 1, 0),
                decoded_vals: Some(Arc::from(col1)),
                ..VkChunk::default()
            }),
        ],
    });
    assert!(!vk_job_is_fast(&job, SIFT_VK_SHARED_ANY)); // arithmetic ops use VM kernel

    let mut backend = SoftwareVkBackend::default();
    let cfg = GpuGucConfig::with_mode(GpuMode::On);
    let mut notice = GpuNoticeState::new();
    let outcome = execute_gpu_job_with_fallback(&cfg, &mut notice, 1000, &mut backend, &job);
    let GpuExecOutcome::Complete { groups, .. } = outcome else {
        return Err(SiftError::Invariant {
            msg: format!("expected Complete, got {outcome:?}"),
        });
    };
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].rows, 2);
    assert_eq!(groups[0].aggs[0], GpuAggValue::Count(2));
    assert_eq!(
        groups[0].aggs[1],
        GpuAggValue::SumI128 { sum: 150, count: 2 }
    );
    Ok(())
}

#[test]
fn cost_arbitration_routes_warm_large_hash_to_gpu_and_tiny_to_cpu() {
    let cfg = GpuGucConfig::with_mode(GpuMode::Auto);

    let tiny = GpuCostInput {
        mode: VkMode::Ungrouped,
        rows: 5_000.0,
        scan_rows: 5_000.0,
        enc_bytes: 40_000.0,
        cold_share: 1.0,
        ..GpuCostInput::default()
    };
    assert!(matches!(
        arbitrate_gpu(&cfg, &tiny),
        GpuRouteDecision::UseCpu {
            reason: GpuCpuFallbackReason::BelowMinRows,
            ..
        }
    ));

    let warm_big_hash = GpuCostInput {
        mode: VkMode::Hash,
        fast: true,
        rows: 10_000_000.0,
        scan_rows: 10_000_000.0,
        enc_bytes: 80_000_000.0,
        cold_share: 0.0, // warm VRAM cache
        groups: 500_000.0,
        table_words: 4_000_000.0,
        ncols: 3,
        nops: 4,
        nkeys: 1,
        naggs: 2,
        njobs: 1,
        parallel_workers: 4,
        ..GpuCostInput::default()
    };
    let cpu = gpu_cost_cpu_ms(&warm_big_hash);
    let gpu = gpu_cost_gpu_ms(&warm_big_hash);
    assert!(gpu < cpu);
    assert!(matches!(
        arbitrate_gpu(&cfg, &warm_big_hash),
        GpuRouteDecision::UseGpu { .. }
    ));

    let off_cfg = GpuGucConfig::with_mode(GpuMode::Off);
    assert!(matches!(
        arbitrate_gpu(&off_cfg, &warm_big_hash),
        GpuRouteDecision::UseCpu {
            reason: GpuCpuFallbackReason::Disabled,
            ..
        }
    ));
}

#[test]
fn shm_eight_slot_protocol_and_cancel_handshake() -> Result<(), SiftError> {
    let shm = SiftGpuShm::new();
    assert_eq!(shm.slot_count(), SIFT_GPU_SLOTS);
    shm.set_worker_ready(4242, 10_000_000);
    assert!(shm.worker_fresh(15_000_000));
    assert!(!shm.worker_fresh(25_000_000)); // > 10s stale

    // Claim all 8 slots; 9th fails.
    let mut claims = Vec::new();
    for pid in 100..108 {
        let c = shm.claim_slot(pid).ok_or_else(|| SiftError::Invariant {
            msg: "expected free slot".to_owned(),
        })?;
        claims.push(c);
    }
    assert!(shm.claim_slot(999).is_none());

    // Submit slot 0, worker processes and finishes, backend reads result -> Free.
    shm.submit_job(claims[0], VkJob::default(), 512, false, String::new())?;
    assert_eq!(
        shm.slot_state(claims[0].slot_idx),
        Some(GpuSlotState::Submitted)
    );
    let (w_claim, _job) = shm.worker_take_next().ok_or_else(|| SiftError::Invariant {
        msg: "worker should see submitted slot".to_owned(),
    })?;
    assert_eq!(w_claim, claims[0]);
    assert_eq!(
        shm.slot_state(claims[0].slot_idx),
        Some(GpuSlotState::Running)
    );

    shm.worker_finish(
        w_claim,
        sift_gpu::VkResult {
            status: VkStatus::Ok,
            ngroups: 1,
            ..sift_gpu::VkResult::default()
        },
        None,
    );
    let (st, res, err) = shm
        .take_result(claims[0])
        .ok_or_else(|| SiftError::Invariant {
            msg: "backend should read finished result".to_owned(),
        })?;
    assert_eq!(st, VkStatus::Ok);
    assert!(res.is_some());
    assert!(err.is_empty());
    assert_eq!(shm.slot_state(claims[0].slot_idx), Some(GpuSlotState::Free));

    // Cancellation handshake: backend abandons a Running slot, worker frees it on finish.
    shm.submit_job(claims[1], VkJob::default(), 512, false, String::new())?;
    let (w1, _) = shm.worker_take_next().ok_or_else(|| SiftError::Invariant {
        msg: "expected slot 1".to_owned(),
    })?;
    shm.abandon_slot(claims[1]);
    assert_eq!(
        shm.slot_state(claims[1].slot_idx),
        Some(GpuSlotState::Running)
    );
    shm.worker_finish(w1, sift_gpu::VkResult::default(), None);
    assert_eq!(shm.slot_state(claims[1].slot_idx), Some(GpuSlotState::Free));

    // Remaining Claimed slots freed directly on abandon.
    for &c in &claims[2..] {
        shm.abandon_slot(c);
        assert_eq!(shm.slot_state(c.slot_idx), Some(GpuSlotState::Free));
    }
    Ok(())
}

#[test]
fn chunk_key_cache_dead_bitmap_and_zstd_unwrap() -> Result<(), SiftError> {
    // Part/granule eligibility: L0 refused, L1+ checked against snap_xmin.
    assert!(sift_gpu_part_eligible(0, 1, 10, 100).is_err());
    assert_eq!(
        sift_gpu_part_eligible(1, 1, 50, 100),
        Ok(GpuVisClass::AllVisible)
    );
    assert_eq!(
        sift_gpu_part_eligible(1, 50, 150, 100),
        Ok(GpuVisClass::PerRow)
    );
    assert!(sift_gpu_granule_eligible(false, 80, 100));
    assert!(!sift_gpu_granule_eligible(false, 120, 100));

    // Dead-row bitmap combining DV + pending TIDs.
    let mut dead = DeadRowMask::EMPTY;
    dead.merge_dv_words(&[0b1010]); // rows 1 and 3 dead via DV
    let tids = [10u64, 20, 30, 40, 50];
    let pending = [30u64, 50];
    let total_dead = dead.add_pending_tids(&tids, &pending);
    assert_eq!(total_dead, 4);
    assert!(!dead.is_dead(0));
    assert!(dead.is_dead(1) && dead.is_dead(2) && dead.is_dead(3) && dead.is_dead(4));

    // Zstd unwrap -> raw GPU chunk payload.
    let raw = b"hello gpu chunk payload repeating repeating repeating!";
    let comp: Vec<u8> = raw.iter().map(|b| b ^ 0xA5).collect();
    let mut wrapped = Vec::with_capacity(5 + comp.len());
    wrapped.push(GPU_WRAP_ZSTD);
    wrapped.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    wrapped.extend_from_slice(&comp);
    let unwrapped = unwrap_gpu_chunk_blob_with(&wrapped, |src, dst| {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d = s ^ 0xA5;
        }
        Ok(())
    })?;
    assert_eq!(unwrapped[0], GPU_WRAP_NONE);
    assert_eq!(&unwrapped[5..], raw);

    // SiftVkKey LRU cache residency and eviction.
    let mut cache = GpuChunkCache::new(16);
    let k0 = sift_gpu_chunk_key(1, 2, 3, 1, 1, 0, 0);
    let k1 = sift_gpu_chunk_key(1, 2, 3, 1, 1, 0, 1);
    let k2 = sift_gpu_chunk_key(1, 2, 3, 1, 2, 0, 0); // new part_gen
    assert!(cache.insert(k0, Arc::from([1u8; 8])));
    assert!(cache.insert(k1, Arc::from([2u8; 8])));
    let _ = cache.get(&k0); // touch k0 so k1 becomes LRU
    assert!(cache.insert(k2, Arc::from([3u8; 8]))); // evicts k1
    let mut res = [false; 3];
    assert_eq!(cache.resident_batch(&[k0, k1, k2], &mut res), 2);
    assert_eq!(res, [true, false, true]);
    Ok(())
}

#[test]
fn partial_status_and_cpu_continuation_produce_exact_parity() -> Result<(), SiftError> {
    // 12 rows across 6 distinct keys (0..6), but GPU hash table capped at 3 groups
    // with `partial = true`. GPU aggregates first 3 groups and emits `retry` bitmap
    // for rows belonging to the remaining 3 groups; CPU continuation finishes them!
    let keys = vec![0i64, 1, 2, 3, 4, 5, 0, 1, 2, 3, 4, 5];
    let vals = vec![10i64, 20, 30, 40, 50, 60, 1, 2, 3, 4, 5, 6];

    let mut emitter = GpuEmitter::new();
    let rk = emitter
        .load_col(0, VkValType::I64)
        .map_err(|e| SiftError::InvalidParam {
            msg: format!("{e:?}"),
        })?;
    let rv = emitter
        .load_col(1, VkValType::I64)
        .map_err(|e| SiftError::InvalidParam {
            msg: format!("{e:?}"),
        })?;

    let mut job = VkJob {
        mode: VkMode::Hash,
        partial: true,
        max_hash_groups: Some(3),
        ..VkJob::default()
    };
    emitter
        .apply_to_job(
            &mut job,
            SIFT_VK_NONE8,
            &[rk],
            &[VkAggSpec {
                kind: VkAggKind::SumI,
                vreg: rv,
                freg: SIFT_VK_NONE8,
            }],
        )
        .map_err(|e| SiftError::InvalidParam {
            msg: format!("{e:?}"),
        })?;
    job.granules.push(VkGranule {
        id: 0,
        nrows: keys.len() as u32,
        dead: None,
        cols: vec![
            Some(VkChunk {
                key: sift_gpu_chunk_key(1, 1, 1, 1, 1, 0, 0),
                decoded_vals: Some(Arc::from(keys.clone())),
                ..VkChunk::default()
            }),
            Some(VkChunk {
                key: sift_gpu_chunk_key(1, 1, 1, 1, 1, 1, 0),
                decoded_vals: Some(Arc::from(vals.clone())),
                ..VkChunk::default()
            }),
        ],
    });

    let mut backend = SoftwareVkBackend::default();
    let cfg = GpuGucConfig::with_mode(GpuMode::On);
    let mut notice = GpuNoticeState::new();

    let GpuExecOutcome::Partial { groups, retry } =
        execute_gpu_job_with_fallback(&cfg, &mut notice, 1000, &mut backend, &job)
    else {
        return Err(SiftError::Invariant {
            msg: "expected GpuExecOutcome::Partial".to_owned(),
        });
    };

    assert_eq!(groups.len(), 3);
    assert_eq!(retry.total_retry_rows(), 6);

    // Fold GPU partial groups + CPU continuation over ONLY retry rows.
    let mut combined: BTreeMap<i64, i128> = BTreeMap::new();
    for g in groups {
        let k = g.keys[0].ok_or_else(|| SiftError::Invariant {
            msg: "missing key".to_owned(),
        })?;
        if let GpuAggValue::SumI128 { sum, .. } = g.aggs[0] {
            *combined.entry(k).or_insert(0) += sum;
        }
    }
    for r in 0..keys.len() {
        if retry.row_needs_retry(0, r) {
            *combined.entry(keys[r]).or_insert(0) += i128::from(vals[r]);
        }
    }

    let expected: BTreeMap<i64, i128> =
        [(0, 11), (1, 22), (2, 33), (3, 44), (4, 55), (5, 66)].into();
    assert_eq!(combined, expected);

    // Inject VkStatus::Lost -> graceful fallback + once-per-session NOTICE + 30s cooldown.
    backend.inject_next_status(VkStatus::Lost);
    let fb = execute_gpu_job_with_fallback(&cfg, &mut notice, 5_000, &mut backend, &job);
    assert!(matches!(
        fb,
        GpuExecOutcome::FallbackCpu {
            status: VkStatus::Lost,
            notice: Some(_)
        }
    ));
    assert!(notice.in_retry_cooldown(10_000));
    assert!(!notice.in_retry_cooldown(40_000));
    let fb2 = execute_gpu_job_with_fallback(&cfg, &mut notice, 10_000, &mut backend, &job);
    assert!(matches!(
        fb2,
        GpuExecOutcome::FallbackCpu { notice: None, .. }
    ));
    Ok(())
}

#[cfg(not(feature = "vulkan"))]
#[test]
fn stub_backend_forces_off_and_notifies_once() {
    let cfg = GpuGucConfig::with_mode(GpuMode::Auto);
    assert_eq!(cfg.effective_mode(), GpuMode::Off);
    let mut notice = GpuNoticeState::new();
    let o1 = sift_gpu::StubVkBackend::try_gpu_agg(&cfg, &mut notice);
    let o2 = sift_gpu::StubVkBackend::try_gpu_agg(&cfg, &mut notice);
    assert!(matches!(
        o1,
        GpuExecOutcome::FallbackCpu {
            notice: Some(_),
            ..
        }
    ));
    assert!(matches!(
        o2,
        GpuExecOutcome::FallbackCpu { notice: None, .. }
    ));
}

#[cfg(feature = "vulkan")]
#[test]
fn vulkan_feature_seat_slabs_ring_and_spv_catalog() {
    use sift_gpu::{SIFT_VK_SLAB_BYTES, SpvKernel, VkBackend, VkDeviceSeat};

    assert_eq!(SpvKernel::ALL.len(), 11);
    assert_eq!(SpvKernel::Hash.expected_words(), 16_605);
    let mut seat = VkDeviceSeat::new(512 << 20, 128 << 20);
    assert!(seat.follow("", true, 128 << 20, 1_000));
    assert_eq!(seat.opens, 1);
    assert!(seat.is_usable());

    let (s0, off0) = seat.slabs.alloc(1024).unwrap_or((99, 99));
    assert_eq!((s0, off0), (0, 0));
    assert_eq!(seat.slabs.allocated_bytes(), SIFT_VK_SLAB_BYTES);

    let fitted = seat.slabs.fit_cache_for_tables(300 << 20);
    assert!(fitted >= sift_gpu::SIFT_VK_CACHE_MIN);
    let _ = seat.run_job(&VkJob::default());
    assert_eq!(seat.ring.submissions(), 1);
    seat.release_idle(true);
    assert_eq!(seat.slabs.slab_count(), 0);
}
