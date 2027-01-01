use sift_f2_manifest::meta::edit::MetaEdit;
use sift_f2_manifest::wire::{SIFT_COL_MAINT_ERR_LEN, SiftColMetaPageData};
use sift_f2_wire::abi_consts::storage::{
    SIFT_META_FLAG_DELETES_HEARD as HEARD, SIFT_META_FLAG_QUARANTINED as QUARANTINED,
    SIFT_META_FLAG_TRACK_PROBED as PROBED,
};

#[test]
fn tracking_checks_identity_and_preserves_unrelated_flags() {
    let probe = MetaEdit::Probed { witness: 1, xid: 2 };
    let attempt = MetaEdit::TryHeard { witness: 1, xid: 2 };
    for flags in 0..=255 {
        for witness in [0, 1] {
            for xid in [0, 2] {
                let mut m = SiftColMetaPageData {
                    state_flags: flags,
                    track_witness: witness,
                    track_xid: xid,
                    ..Default::default()
                };
                let same_probe = flags & PROBED != 0 && witness == 1 && xid == 2;
                assert_eq!(attempt.should_apply(&m), same_probe && flags & QUARANTINED == 0);
                assert_eq!(probe.should_apply(&m), !same_probe || flags & HEARD != 0);
                let other = flags & !(PROBED | HEARD);
                probe.apply(&mut m);
                assert_eq!(m.state_flags, other | PROBED);
                assert_eq!((m.track_witness, m.track_xid), (1, 2));
                assert!(!probe.should_apply(&m));
                let heard = MetaEdit::Heard { witness: 3, xid: 4 };
                assert!(heard.should_apply(&m));
                heard.apply(&mut m);
                assert_eq!(m.state_flags, other | PROBED | HEARD);
                assert_eq!((m.track_witness, m.track_xid), (3, 4));
                MetaEdit::Clear.apply(&mut m);
                assert_eq!(m.state_flags, other);
                assert_eq!((m.track_witness, m.track_xid), (0, 0));
            }
        }
    }
}

#[test]
fn confirmed_probe_and_copy_trigger() {
    let mut m = SiftColMetaPageData::default();
    MetaEdit::Probed { witness: 7, xid: 9 }.apply(&mut m);
    let attempt = MetaEdit::TryHeard { witness: 7, xid: 9 };
    assert!(attempt.should_apply(&m));
    attempt.apply(&mut m);
    MetaEdit::CopyTrigger(u32::MAX).apply(&mut m);
    assert_eq!(m.next_vblock, u64::from(u32::MAX));
    assert_eq!(m.state_flags, PROBED | HEARD);
    assert_eq!((m.track_witness, m.track_xid), (7, 9));
}

#[test]
fn failure_counters_saturate_and_keep_first_or_quarantined_message() {
    let mut m = SiftColMetaPageData { failures_total: u32::MAX - 2, ..Default::default() };
    for (ts, code, expected) in [(1, 5, 1), (2, 5, 1), (3, 6, 3)] {
        MetaEdit::Failure { errcode: code, now_ts: ts, msg: &[ts as u8; SIFT_COL_MAINT_ERR_LEN] }.apply(&mut m);
        assert_eq!(m.maint_errcode, code);
        assert_eq!(m.maint_errmsg, [expected; SIFT_COL_MAINT_ERR_LEN]);
        assert_eq!(m.maint_failed_at, ts);
        assert_eq!(m.failures_consec, ts as u32);
        assert_eq!(m.failures_total, u32::MAX - 1);
    }
    m.state_flags = 1 << 6;
    m.failures_consec = u32::MAX - 1;
    MetaEdit::Failure { errcode: 7, now_ts: 4, msg: &[4; SIFT_COL_MAINT_ERR_LEN] }.apply(&mut m);
    assert_eq!(m.maint_errcode, 6);
    assert_eq!(m.maint_errmsg, [3; SIFT_COL_MAINT_ERR_LEN]);
    assert_eq!(m.maint_failed_at, 4);
    assert_eq!(m.failures_consec, u32::MAX - 1);
}

#[test]
fn copy_trigger_distinguishes_a_damaged_page_from_another_trigger() {
    use sift_f2_manifest::meta::edit::copies_trigger;
    use sift_f2_wire::caps::{SIFT_FORMAT2_MAJOR, SIFT_MAGIC};
    use sift_f2_wire::page::{BLCKSZ, PageWriter, SiftPageType};
    let mut meta = SiftColMetaPageData { next_vblock: 41, ..Default::default() };
    meta.common.magic = SIFT_MAGIC;
    meta.common.format_major = SIFT_FORMAT2_MAJOR;
    let mut page = [0; BLCKSZ];
    let mut writer = PageWriter::init(&mut page, SiftPageType::Meta, 0, 0);
    let mut data = [0; SiftColMetaPageData::WIRE_SIZE];
    meta.encode(&mut data).unwrap();
    writer.write_payload_at(0, &data).unwrap();
    assert!(copies_trigger(&page, 41).unwrap());
    assert!(!copies_trigger(&page, 42).unwrap());
    page.fill(0);
    assert!(copies_trigger(&page, 41).is_err());
}
