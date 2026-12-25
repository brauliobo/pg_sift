#![forbid(unsafe_code)]

use sift_host::SiftError;
use sift_table_am::{
    IndexCostEstimate, ReplicaIdentity, SIFT_TBL_CHANGE_HDR_SIZE, SIFT_TBL_COST_UNIT_US,
    SIFT_TBL_LEGACY_RMGR_ID, SIFT_TBL_LOG_MAX_BYTES, SIFT_TBL_RMGR_ID, TableFetchModel,
    TblChangeHeader, TblChangeRecord, TblWalOp, ToastExpansionMeta, WalRelLocator,
    XLOG_SIFT_TBL_DELETE, XLOG_SIFT_TBL_INSERT, XLOG_SIFT_TBL_UPDATE, check_log_size_limit,
    check_publication_decode, clamp_row_est, describe_record, estimate_table_fetch_price,
    extract_old_key_attrs, is_supported_rmgr_id, priced_index_cost, should_emit_decoded_change,
};

#[test]
fn rmgr_152_and_legacy_wire_round_trip_insert_update_delete()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(SIFT_TBL_RMGR_ID, 152);
    assert_eq!(SIFT_TBL_LEGACY_RMGR_ID, 128);
    assert_eq!(SIFT_TBL_CHANGE_HDR_SIZE, 20);
    assert!(is_supported_rmgr_id(152));
    assert!(is_supported_rmgr_id(128));
    assert!(!is_supported_rmgr_id(153));

    let loc = WalRelLocator {
        spc_oid: 1663,
        db_oid: 16384,
        rel_number: 24576,
    };

    // Exact 20-byte header layout parity with C `SiftTblChange`.
    let hdr = TblChangeHeader {
        rlocator: loc,
        newlen: 32,
        oldlen: 12,
    };
    let raw_hdr = hdr.encode();
    assert_eq!(raw_hdr.len(), 20);
    assert_eq!(
        u32::from_le_bytes([raw_hdr[0], raw_hdr[1], raw_hdr[2], raw_hdr[3]]),
        1663
    );
    assert_eq!(
        u32::from_le_bytes([raw_hdr[4], raw_hdr[5], raw_hdr[6], raw_hdr[7]]),
        16384
    );
    assert_eq!(
        u32::from_le_bytes([raw_hdr[8], raw_hdr[9], raw_hdr[10], raw_hdr[11]]),
        24576
    );
    assert_eq!(
        u32::from_le_bytes([raw_hdr[12], raw_hdr[13], raw_hdr[14], raw_hdr[15]]),
        32
    );
    assert_eq!(
        u32::from_le_bytes([raw_hdr[16], raw_hdr[17], raw_hdr[18], raw_hdr[19]]),
        12
    );
    assert_eq!(TblChangeHeader::decode(&raw_hdr)?, hdr);

    // INSERT with TOAST expansion metadata.
    let mut ins = TblChangeRecord::insert(loc, 701, vec![0xAA; 40]);
    ins.origin_id = 3;
    ins.toast_meta = ToastExpansionMeta {
        expanded_attrs: vec![2, 5],
        expanded_bytes: 1024,
    };
    let (ins_info, ins_main) = ins.encode_pg_main_data()?;
    assert_eq!(ins_info, XLOG_SIFT_TBL_INSERT);
    assert_eq!(
        describe_record(ins_info | 0x05, &ins_main),
        "rel 1663/16384/24576 new 40 old 0 bytes"
    );
    let ins_dec = TblChangeRecord::decode_pg_main_data(
        SIFT_TBL_RMGR_ID,
        ins_info | 0x05, // low 4 XLR_INFO_MASK bits must be masked off
        &ins_main,
        701,
        0,
        3,
    )?;
    assert_eq!(ins_dec.op, TblWalOp::Insert);
    assert_eq!(ins_dec.new_tuple.as_deref(), Some(&[0xAA; 40][..]));
    assert!(ins_dec.old_key.is_none());

    let ins_frame = ins.encode_wal_frame()?;
    assert_eq!(TblChangeRecord::decode_wal_frame(&ins_frame)?, ins);

    // UPDATE with old replica-identity key and new tuple.
    let upd = TblChangeRecord::update(loc, 702, 701, vec![0xBB; 28], Some(vec![0x11; 8]));
    let (upd_info, upd_main) = upd.encode_pg_main_data()?;
    assert_eq!(upd_info, XLOG_SIFT_TBL_UPDATE);
    assert_eq!(TblWalOp::from_info(upd_info), Some(TblWalOp::Update));
    assert_eq!(TblWalOp::Update.identify(), "UPDATE");
    let upd_frame = upd.encode_wal_frame()?;
    assert_eq!(TblChangeRecord::decode_wal_frame(&upd_frame)?, upd);
    let upd_dec = TblChangeRecord::decode_pg_main_data(
        SIFT_TBL_LEGACY_RMGR_ID,
        upd_info,
        &upd_main,
        702,
        701,
        0,
    )?;
    assert_eq!(upd_dec.rmgr_id, SIFT_TBL_LEGACY_RMGR_ID);
    assert_eq!(upd_dec.old_key.as_deref(), Some(&[0x11; 8][..]));

    // DELETE with old key, and DELETE with REPLICA IDENTITY NOTHING (empty old_key).
    let del = TblChangeRecord::delete(loc, 703, Some(vec![0xCC; 16]));
    let (del_info, del_main) = del.encode_pg_main_data()?;
    assert_eq!(del_info, XLOG_SIFT_TBL_DELETE);
    assert_eq!(TblWalOp::Delete.identify(), "DELETE");
    let del_frame = del.encode_wal_frame()?;
    assert_eq!(TblChangeRecord::decode_wal_frame(&del_frame)?, del);
    assert_eq!(
        describe_record(del_info, &del_main),
        "rel 1663/16384/24576 new 0 old 16 bytes"
    );

    let del_empty = TblChangeRecord::delete(loc, 704, None);
    let del_empty_frame = del_empty.encode_wal_frame()?;
    assert_eq!(
        TblChangeRecord::decode_wal_frame(&del_empty_frame)?,
        del_empty
    );
    Ok(())
}

#[test]
fn rmgr_152_corruption_and_guard_rejection() -> Result<(), Box<dyn std::error::Error>> {
    let loc = WalRelLocator {
        spc_oid: 1663,
        db_oid: 16384,
        rel_number: 99,
    };
    let rec = TblChangeRecord::update(loc, 10, 9, vec![1, 2, 3, 4], Some(vec![5, 6]));
    let mut frame = rec.encode_wal_frame()?;

    // 1. Single bit flip inside payload triggers CRC32C rejection.
    let last_payload = frame.len() - 6;
    frame[last_payload] ^= 0x01;
    assert!(matches!(
        TblChangeRecord::decode_wal_frame(&frame),
        Err(SiftError::CorruptOtherData { .. })
    ));

    // 2. Truncated main data & extra trailing byte rejected.
    let (info, main) = rec.encode_pg_main_data()?;
    assert!(matches!(
        TblChangeRecord::decode_pg_main_data(
            SIFT_TBL_RMGR_ID,
            info,
            &main[..main.len() - 1],
            10,
            9,
            0
        ),
        Err(SiftError::CorruptOtherData { .. })
    ));
    let mut extended = main.clone();
    extended.push(0xFF);
    assert!(matches!(
        TblChangeRecord::decode_pg_main_data(SIFT_TBL_RMGR_ID, info, &extended, 10, 9, 0),
        Err(SiftError::CorruptOtherData { .. })
    ));
    assert_eq!(describe_record(info, &main[..10]), "invalid: 10 bytes");

    // 3. Unknown RMGR ID or unknown opcode rejected.
    assert!(matches!(
        TblChangeRecord::decode_pg_main_data(153, info, &main, 10, 9, 0),
        Err(SiftError::CorruptOtherData { .. })
    ));
    assert!(matches!(
        TblChangeRecord::decode_pg_main_data(SIFT_TBL_RMGR_ID, 0x30, &main, 10, 9, 0),
        Err(SiftError::CorruptOtherData { .. })
    ));

    // 4. Op payload invariant violations rejected.
    let bad_insert = TblChangeRecord {
        old_key: Some(vec![1]),
        ..TblChangeRecord::insert(loc, 1, vec![2])
    };
    assert!(bad_insert.encode_pg_main_data().is_err());
    let bad_delete = TblChangeRecord {
        new_tuple: Some(vec![1]),
        ..TblChangeRecord::delete(loc, 1, None)
    };
    assert!(bad_delete.encode_pg_main_data().is_err());

    // 5. EXT-05 size guard rejects oversized payloads.
    assert!(matches!(
        check_log_size_limit(SIFT_TBL_LOG_MAX_BYTES, 0),
        Err(SiftError::Limit { .. })
    ));

    // 6. Replica identity extraction & publication guards.
    let row = vec![Some("pk"), Some("val"), Some("wide")];
    assert_eq!(
        extract_old_key_attrs(ReplicaIdentity::Nothing, &[1], &row),
        None
    );
    assert_eq!(
        extract_old_key_attrs(ReplicaIdentity::Full, &[1], &row),
        Some(row.clone())
    );
    assert_eq!(
        extract_old_key_attrs(ReplicaIdentity::Default, &[1], &row),
        Some(vec![Some("pk"), None, None])
    );

    assert!(matches!(
        check_publication_decode("t", true, true, true, false, false),
        Err(SiftError::Unsupported { .. })
    ));
    assert!(check_publication_decode(
        "t", true, true, true, false, true
    )?);
    assert!(check_publication_decode(
        "t", true, true, false, true, true
    )?);
    assert!(!check_publication_decode(
        "t", true, false, true, true, true
    )?);
    assert!(should_emit_decoded_change(
        16384, 16384, true, true, false, false
    ));
    assert!(!should_emit_decoded_change(
        16384, 99999, true, true, false, false
    ));
    assert!(!should_emit_decoded_change(
        16384, 16384, true, true, true, false
    ));
    Ok(())
}

#[test]
fn fetch_price_pricing_monotonic_and_correlation_sensitive() {
    assert_eq!(SIFT_TBL_COST_UNIT_US, 10.0);
    assert_eq!(clamp_row_est(0.2), 1.0);
    assert_eq!(clamp_row_est(f64::NAN), 1.0);
    assert_eq!(clamp_row_est(12.6), 13.0);

    let model = TableFetchModel {
        granule_rows: 1000.0,
        total_granules: 100.0,
        per_granule_us: 100.0,
        per_row_us: 1.0,
        is_index_only: false,
    };

    let p_seq = estimate_table_fetch_price(&model, 500.0, 1.0);
    let p_rand = estimate_table_fetch_price(&model, 500.0, 0.0);
    assert!(p_seq > 0.0);
    assert!(p_rand > p_seq);

    let p_more = estimate_table_fetch_price(&model, 5000.0, 0.5);
    let p_less = estimate_table_fetch_price(&model, 500.0, 0.5);
    assert!(p_more > p_less);

    let ios_model = TableFetchModel {
        is_index_only: true,
        ..model
    };
    assert_eq!(estimate_table_fetch_price(&ios_model, 500.0, 0.0), 0.0);

    let base = IndexCostEstimate {
        startup: 0.5,
        total: 12.0,
        selectivity: 0.01,
        correlation: 0.25,
        pages: 4.0,
    };
    let priced = priced_index_cost(base, 100_000.0, |rows, corr| {
        estimate_table_fetch_price(&model, rows, corr)
    });
    assert_eq!(priced.startup, base.startup);
    assert!(priced.total > base.total);
}
