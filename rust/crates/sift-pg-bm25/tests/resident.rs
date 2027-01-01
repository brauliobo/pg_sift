use sift_bm25::bitmap::ContainerType;
use sift_bm25::dict::SIFT_TERM_SPARSE;
use sift_bm25::posting::postw_logic::{CBmw128, encode_blob_into, plan_encode};
use sift_pg_bm25::posting::Resident;
use sift_pg_bm25::{SIFT_LIST, SiftTermInfo};

fn valid(info: &SiftTermInfo, blob: &[u8]) -> bool {
    unsafe { Resident::attach(info, blob, true) }.is_ok_and(|(data, _)| data.check(info))
}

#[test]
fn resident_sidecars_match_writer_and_reject_truncation() {
    for (n, grouped_min, fmt11, frequency) in [
        (8, 100, false, 1),
        (2050, 3000, true, 1),
        (2050, 3000, true, 23),
        (513, 0, false, 2),
        (3000, 0, true, 18),
        (3000, 0, true, 1),
    ] {
        let keys: Vec<_> = (0..n as u64).map(|i| (i << 16) + 1).collect();
        let tf = vec![frequency; n];
        let nnib = if frequency > 1 { n as u32 } else { 0 };
        let nesc = if frequency >= 17 { nnib } else { 0 };
        let auto = ContainerType::Auto;
        let plan = plan_encode(&keys, &tf, nnib, nesc, grouped_min, auto, true, fmt11, false, false, 0);
        let mut blob = vec![0; plan.total as usize];
        let blocks = vec![CBmw128 { max_tf: frequency, min_dl: 10, flags: 0 }; plan.nbmw as usize];
        assert!(encode_blob_into(
            &plan,
            &keys,
            &tf,
            &vec![254; n],
            nnib,
            auto,
            true,
            fmt11,
            &blocks,
            CBmw128::default(),
            0,
            false,
            &[],
            &[],
            &mut blob
        ));
        let info = SiftTermInfo {
            df: n as u32,
            nnib,
            flags: plan.flags,
            codec_len: plan.clen,
            post_len: plan.total,
            ..Default::default()
        };
        assert!(valid(&info, &blob), "{plan:?}");
        let bounds = unsafe { Resident::attach(&info, &blob, true) }.unwrap().0.block_bounds();
        let mut padded = vec![0u8; blob.len() + 8];
        for off in 0..8 {
            padded[off..off + blob.len()].copy_from_slice(&blob);
            let attached = unsafe { Resident::attach(&info, &padded[off..off + blob.len()], true) };
            assert!(attached.as_ref().is_ok_and(|(data, _)| data.check(&info)), "{plan:?} at {off}");
            assert_eq!(attached.unwrap().0.block_bounds(), bounds, "{plan:?} at {off}");
        }
        for len in (plan.clen as usize - 1)..blob.len() {
            assert!(!valid(&info, &blob[..len]), "{plan:?} at {len}");
        }
    }
}

#[test]
fn list_count_stops_at_the_codec_boundary() {
    let info = SiftTermInfo { df: 1, flags: SIFT_TERM_SPARSE, codec_len: 4, ..Default::default() };
    let blob = [SIFT_LIST as u8, 0, 129, 128, 0, 0, 0, 0];
    assert!(matches!(unsafe { Resident::attach(&info, &blob, false) }, Err(sift_pg_bm25::posting::Damage::Codec(_))));
}

#[test]
fn list_seek_uses_the_last_restart_before_the_key_and_never_rewinds() {
    use sift_bm25::posting::SIFT_LIST_RESTART_STEP;
    use sift_bm25::posting::tf::{CTfPos, list_restart_seek_plan, list_tf_seek};
    let step = SIFT_LIST_RESTART_STEP as u32;
    let mut records = [[0u8; 24]; 2];
    for (i, raw) in records.iter_mut().enumerate() {
        let n = (i + 1) as u64;
        raw[..8].copy_from_slice(&(n * 50).to_le_bytes());
        raw[8..16].copy_from_slice(&(n * 100).to_le_bytes());
        raw[16..20].copy_from_slice(&(n as u32 * 4).to_le_bytes());
        raw[20..].copy_from_slice(&(n as u32 * 2).to_le_bytes());
    }
    assert_eq!(list_restart_seek_plan(&records, 100, 0, 110), Ok(None));
    assert_eq!(list_restart_seek_plan(&records, 200, 0, 110), Ok(Some((50, 100, step))));
    assert_eq!(list_restart_seek_plan(&records, 201, 0, 110), Ok(Some((100, 200, step * 2))));
    assert_eq!(list_restart_seek_plan(&records, 200, step, 110), Ok(None));
    assert!(list_restart_seek_plan(&records, 201, 0, 99).is_err());
    let pos = list_tf_seek(CTfPos::default(), step * 2, &records, &[], &[], 8).unwrap();
    assert_eq!((pos.rank, pos.nib, pos.esc), (step * 2, 8, 4));
}

#[test]
fn live_and_cached_limits_only_lower_matching_block_bounds() {
    use sift_abi::ffi::CRelFileLocator;
    use sift_pg_bm25::bmw128::{SiftLive2BoundEntryC, sift_rs_live2_apply_bounds};
    use sift_pg_bm25::consts::SIFT_BLKS_PER_SB;
    use sift_pg_bm25::deadkeys::{sift_rs_deadkeys_apply_bounds, sift_rs_deadkeys_note_bound};

    let rel = CRelFileLocator::default();
    let entry = SiftLive2BoundEntryC { post_off: 12, sb: 2, pad: 0, blk: [90; SIFT_BLKS_PER_SB] };
    for (i, limit) in (0..SIFT_BLKS_PER_SB).zip([70, 100, 40, 80].into_iter().cycle()) {
        sift_rs_deadkeys_note_bound(rel, 3, 12, 2, i as i32, limit, 4096, 1, false);
    }
    for initial in 0..=u8::MAX {
        let mut bounds = [initial; SIFT_BLKS_PER_SB];
        assert!(!sift_rs_live2_apply_bounds(&[entry], 13, 2, &mut bounds));
        assert!(!sift_rs_deadkeys_apply_bounds(rel, 4, 12, 2, &mut bounds, 2));
        assert_eq!(bounds, [initial; SIFT_BLKS_PER_SB]);
        assert!(sift_rs_live2_apply_bounds(&[entry], 12, 2, &mut bounds));
        assert!(sift_rs_deadkeys_apply_bounds(rel, 3, 12, 2, &mut bounds, 3));
        assert_eq!(bounds, std::array::from_fn(|i| initial.min(90).min([70, 100, 40, 80][i % 4])));
    }
}

#[test]
fn dirty_blocks_follow_page_masks_for_short_and_full_superblocks() {
    use sift_abi::format::SIFT_OFFMASK_WORDS;
    use sift_bm25::walk_verify::sb_dirty_blocks;

    fn check<const N: usize>() {
        let mut rows = [false; N];
        let mut indexes = [0; N];
        let mut masks = [0; 2 * SIFT_OFFMASK_WORDS];
        rows[0] = true;
        rows[N - 1] = true;
        indexes[N - 1] = 1;
        masks[0] = 1;
        masks[SIFT_OFFMASK_WORDS] = 3;
        let mut live = [0; 16];
        live[0] = 1;
        live[8] = 1;
        assert_eq!(sb_dirty_blocks(&rows, &indexes, &masks, &live, 8), 1 << ((N - 1) / 16));
        live[8] = 3;
        assert_eq!(sb_dirty_blocks(&rows, &indexes, &masks, &live, 8), 0);
    }
    check::<8>();
    check::<256>();
}
