use sift_f2_tier::cache_engine::{
    CHUNK_TRAILER_LEN, FoundChunk, StagedChunks, TierCacheEngine, copy_slice_into,
    prime_target_chunk, try_append_batch_get, validate_cache_open_args,
};
use sift_f2_tier::curl_state::{
    CurlMultiState, EASY_POOL_CAP, PolicySignature, SC_COULDNT_CONNECT, SC_OK, TierPolicySession,
    curl_is_transient_error,
};
use sift_f2_tier::fc_shm::{
    CurlHeaderAction, FC_DIR_COUNT, FC_SLOTS_PER_SHARD, FC_STATE_EVICTING, FC_STATE_LIVE,
    FC_STATE_TOMB, FcDirState, FcLoc, FcSlotState, SecRangeSpec, build_object_ranges,
    curl_backoff_ms, curl_parse_header_line, curl_timeout_secs, estimate_tier_backlog,
    fc_dir_ready_op, fc_dir_recover_advance_op, fc_dir_recover_begin_op, fc_dir_recover_end_op,
    fc_dir_register, fc_dir_seg_op, fc_route, fc_shard_insert_loc, fc_shard_pin_loc,
    fc_shard_remove, fc_shard_remove_seg, fc_shard_unpin, strip_object_image_extents,
};

#[test]
fn cache_engine_lru_fds_staging_batch_and_prime() {
    assert!(validate_cache_open_args(10, 4096, 4096).is_ok());
    assert!(validate_cache_open_args(10, 4095, 4096).is_err());
    assert!(validate_cache_open_args(10, 8192, 4097).is_err());
    assert!(validate_cache_open_args(500, 8192, 4096).is_err());

    let mut eng = TierCacheEngine::new(64 * 1024, 4096);
    eng.add((1, 2, 0), 4096);
    eng.add((1, 2, 1), 4096);
    assert_eq!(eng.lru_key(), Some((1, 2, 0)));
    eng.touch((1, 2, 0));
    assert_eq!(eng.lru_key(), Some((1, 2, 1)));
    assert_eq!(eng.stats.resident_chunks, 2);
    assert_eq!(eng.stats.resident_bytes, 2 * (4096 + CHUNK_TRAILER_LEN));

    let g1 = eng.slot_gen(1, 2, 8192, 0, 8192);
    assert_ne!(g1, 0);
    assert_eq!(eng.slot_gen(1, 2, 8192, 0, 0), 0);
    assert_eq!(eng.slot_gen(1, 2, 8192, 8000, 1000), 0);

    let (slot, ev) = eng.pick_oldest_fd_slot();
    assert!(ev.is_none());
    eng.install_fd(slot, (1, 2, 0), 42);
    assert_eq!(eng.find_fd((1, 2, 0)), Some((slot, 42)));
    let (removed, fd) = eng.remove((1, 2, 0)).unwrap();
    assert_eq!(removed.bytes, 4096);
    assert_eq!(fd, Some(42));
    assert_eq!(eng.slot_gen(1, 2, 8192, 0, 8192), 0);

    let mut found = vec![
        FoundChunk {
            hi: 9,
            lo: 9,
            idx: 2,
            bytes: 100,
            mtime_ns: 300,
        },
        FoundChunk {
            hi: 9,
            lo: 9,
            idx: 0,
            bytes: 100,
            mtime_ns: 100,
        },
        FoundChunk {
            hi: 9,
            lo: 9,
            idx: 1,
            bytes: 100,
            mtime_ns: 200,
        },
    ];
    eng.adopt_found_chunks(&mut found);
    // Oldest mtime (idx 0) must sit at the LRU tail.
    assert_eq!(eng.lru_key(), Some((9, 9, 0)));

    let mut dst = vec![0u8; 6];
    let chunk = [10u8, 11, 12, 13, 14, 15, 16, 17];
    copy_slice_into(8, 2, &mut dst, 0, &chunk);
    assert_eq!(dst, vec![12, 13, 14, 15, 16, 17]);

    let mut gets = Vec::new();
    let mut b = 0u64;
    b += try_append_batch_get(&mut gets, 4096, 0, 4096, b).unwrap();
    b += try_append_batch_get(&mut gets, 4096, 8192, 4096, b).unwrap();
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0].len, 12288);
    assert_eq!(b, 12288);

    assert_eq!(prime_target_chunk(4096, false, 0, 0, 1000), Some((0, 1000)));
    assert_eq!(prime_target_chunk(4096, true, 4000, 200, 8192), None);
    assert_eq!(
        prime_target_chunk(4096, true, 4096, 200, 8192),
        Some((1, 4096))
    );

    let mut st = StagedChunks::default();
    st.push(3, b"abc");
    st.push(3, b"def");
    assert_eq!(st.chunks.len(), 1);
    assert_eq!(st.chunks[0].1, b"abc");
}

#[test]
fn fc_shm_shard_pin_unpin_eviction_and_dir_ops() {
    let mut dirs = vec![FcDirState::default(); FC_DIR_COUNT];
    let id = fc_dir_register(&mut dirs, 0x1234, b"/tmp/cache").unwrap();
    assert_eq!(fc_dir_register(&mut dirs, 0x1234, b"/tmp/cache"), Some(id));
    assert!(!fc_dir_ready_op(&mut dirs, 0x1234, false));

    let (claimed, last) = fc_dir_recover_begin_op(&mut dirs, 0x1234, 100, |_| false);
    assert!(claimed);
    assert_eq!(last, 0);
    assert_eq!(
        fc_dir_recover_begin_op(&mut dirs, 0x1234, 200, |_| false),
        (false, 0)
    );
    assert_eq!(
        fc_dir_recover_begin_op(&mut dirs, 0x1234, 200, |p| p == 100),
        (true, 0)
    );
    fc_dir_recover_advance_op(&mut dirs, 0x1234, 5, 6);
    fc_dir_recover_end_op(&mut dirs, 0x1234, 200, true);
    assert!(fc_dir_ready_op(&mut dirs, 0x1234, false));
    assert_eq!(fc_dir_seg_op(&mut dirs, 0x1234, 2, 0, 0), 6);
    assert_eq!(fc_dir_seg_op(&mut dirs, 0x1234, 1, 6, 7), 6);
    assert_eq!(fc_dir_seg_op(&mut dirs, 0x1234, 0, 0, 0), 6);

    let mut slots = vec![FcSlotState::default(); FC_SLOTS_PER_SHARD];
    let mut clk = 0u64;
    let mut te = 0u32;
    let mut tb = 0u64;
    let (_, home) = fc_route(0x1234, 10, 20, 0);
    let loc = FcLoc {
        bytes: 4096,
        seg_id: 2,
        seg_off: 64,
        payload_crc: 0xdeadbeef,
    };
    let (evs, delta) = fc_shard_insert_loc(
        &mut slots,
        &mut clk,
        &mut te,
        &mut tb,
        home,
        0x1234,
        id as u8,
        10,
        20,
        0,
        loc,
        1 << 20,
        16,
    );
    assert!(evs.is_empty());
    assert_eq!(delta, 1);
    assert_eq!(te, 1);

    let pinned = fc_shard_pin_loc(&mut slots, &mut clk, home, 0x1234, 10, 20, 0).unwrap();
    assert_eq!(pinned, loc);
    let (unlink_now, d2) = fc_shard_remove(&mut slots, &mut te, &mut tb, home, 0x1234, 10, 20, 0);
    assert!(!unlink_now);
    assert_eq!(d2, 1);
    assert_eq!(slots[home].state, FC_STATE_EVICTING);

    let ev = fc_shard_unpin(&mut slots, home, 0x1234, 10, 20, 0).unwrap();
    assert_eq!(ev.seg_id, 2);
    assert_eq!(slots[home].state, FC_STATE_TOMB);

    let (_, _) = fc_shard_insert_loc(
        &mut slots,
        &mut clk,
        &mut te,
        &mut tb,
        home,
        0x1234,
        id as u8,
        11,
        22,
        0,
        loc,
        1 << 20,
        16,
    );
    assert_eq!(slots.iter().filter(|s| s.state == FC_STATE_LIVE).count(), 1);
    let d3 = fc_shard_remove_seg(&mut slots, &mut te, &mut tb, 0x1234, 2);
    assert_eq!(d3, 1);
    assert_eq!(te, 0);
}

#[test]
fn curl_state_headers_policy_session_and_maint_helpers() {
    assert_eq!(
        curl_parse_header_line("HTTP/1.1 206 Partial Content\r\n", false, 64),
        CurlHeaderAction::HttpStatus(206)
    );
    assert_eq!(
        curl_parse_header_line("Content-Range: bytes 0-99/1000\r\n", false, 64),
        CurlHeaderAction::ContentRangeOk {
            start: 0,
            end: 99,
            total: 1000
        }
    );
    assert_eq!(
        curl_parse_header_line("Content-Range: bytes 0-99/1000\r\n", true, 64),
        CurlHeaderAction::ContentRangeBad
    );
    assert_eq!(
        curl_parse_header_line("ETag: \"abc123\"\r\n", false, 64),
        CurlHeaderAction::Etag("abc123".to_string())
    );
    assert_eq!(
        curl_parse_header_line("Retry-After: 99\r\n", false, 64),
        CurlHeaderAction::RetryAfterSecs(5)
    );
    assert_eq!(curl_timeout_secs(true, 10 << 20), 10);
    assert!(curl_timeout_secs(false, 10 << 20) > 60);
    assert_eq!(curl_backoff_ms(1, 0), 100);
    assert_eq!(curl_backoff_ms(1, 2), 2000);
    assert!(curl_is_transient_error(SC_COULDNT_CONNECT));
    assert!(!curl_is_transient_error(SC_OK));

    let mut ms = CurlMultiState::new();
    for i in 1..=(EASY_POOL_CAP + 4) {
        let kept = ms.release_easy(i, true);
        assert_eq!(kept, i <= EASY_POOL_CAP);
    }
    assert!(ms.pop_pooled_easy().is_some());
    let xid = ms.add_xfer(10, 1, 100, 200, 300, 400);
    assert_eq!(ms.step_scan(10), (false, true));
    assert_eq!(ms.complete_by_easy(300, SC_OK), Some((100, true, 400)));
    assert_eq!(ms.step_scan(10), (true, false));
    assert_eq!(ms.pop_done(10).unwrap().id, xid);

    let mut sess = TierPolicySession::new();
    let _ = sess.insert(1, 0x1000, 5);
    let sig = PolicySignature {
        uri: "file:///tmp/t".to_string(),
        endpoint: None,
        move_after_us: 1000,
        cache_mb: 64,
        scope_id: 7,
        db_oid: 1,
    };
    sess.mark_loaded(0x1000, sig.clone());
    sess.note_invalidation();
    assert!(sess.needs_revalidate());
    let loaded = sess.loaded_ids();
    assert_eq!(loaded.len(), 1);
    let mut changed = sig;
    changed.cache_mb = 128;
    sess.apply_revalidation(loaded[0].0, Some(&changed));
    let (found, retired) = sess.lookup_and_gc(1, 10, |u| u >= 8);
    assert!(found.is_none());
    assert_eq!(retired, vec![0x1000]);

    let ranges = build_object_ranges(&[
        SecRangeSpec {
            tag: 2,
            flags: 0,
            off: 200_000,
            len: 70_000,
        },
        SecRangeSpec {
            tag: 1,
            flags: 2,
            off: 0,
            len: 100,
        },
        SecRangeSpec {
            tag: 3,
            flags: 0,
            off: 1000,
            len: 10_000,
        },
    ]);
    assert_eq!(ranges.len(), 3);
    assert_eq!(ranges[0].col, 3);
    assert_eq!(ranges[1].col, 2);
    assert_eq!(ranges[2].granule, 1);

    assert_eq!(
        estimate_tier_backlog(&[(false, true, 50, 10, 2), (true, true, 10, 5, 0)], 100, 3),
        5
    );
    let mut img = vec![0xAAu8; 64];
    strip_object_image_extents(&mut img, 16, 2, 8);
    assert!(img[16..32].iter().all(|&b| b == 0));
    assert_eq!(img[15], 0xAA);
}
