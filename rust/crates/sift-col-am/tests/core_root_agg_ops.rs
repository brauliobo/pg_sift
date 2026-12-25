//! Unit tests for safe Rust core/col/agg domain modules in `sift-col-am`.

use sift_col_am::col_names_orch::{
    ConnItem, NAME_TABLE, NameChange, ScopeItem, ScopeRelRef, rewrite_connect, rewrite_pairs,
    rewrite_scope,
};
use sift_col_am::expr_plan::{
    ExprPlanHost, F_DATE_PLI, TAG_CASEEXPR, TAG_CONST, TAG_OPEXPR, TAG_PARAM, run_case_count_pred,
    run_pgexpr_exec, run_strip_zero_interval,
};
use sift_col_am::memtrack_telemetry::{
    MemKinds, MemTelemetry, MemTrace, assert_limit_bytes, classify_leak_kind, parse_rss_anon_kb,
};
use sift_col_am::osa::{
    ModeHost, ModeTable, OsaShipState, group_order_column_spread_ok, group_order_explain_text,
    group_order_sort_attnos, group_order_sweep_eligible, mode_canonical_f8, mode_type_countable,
    osa_lerp, osa_prop,
};
use sift_col_am::qual_contains::{
    NullFoldAction, ScalarLowerAction, classify_null_test_fold, classify_scalar_lower,
    float_int_eligible, format_leaf_path, leaf_int_in_range, plan_path_exists_arms,
};
use sift_col_am::spec_pack::{SpecBin, SpecCol, pack_bin, pack_col, unpack_bin, unpack_col};
use sift_col_am::spool::{
    SPOOL_BLOCK_BYTES, SeekAction, cpu_level_from_flags, cpu_parse_level, cpu_pdep_is_slow,
    plan_local_write, plan_shared_write_step, plan_spool_read, plan_spool_seek, spool_arena_size,
    spool_resident_bytes, stream_align_step, stream_narrow_u64_to_u32,
};
use sift_col_am::src_fold::{FoldRaiseKind, SrcFoldState};
use sift_col_am::vexpr_ext_ops::{
    ExtFuncKind, ExtOpKind, classify_ext_func, classify_ext_op, cmp_op_holds, fold_ascii_case,
    has_high_byte,
};
use sift_host::SiftError;

#[test]
fn osa_mode_ship_and_group_order() {
    assert!(mode_type_countable(23, 0, true, 97, 97, 521));
    assert!(!mode_type_countable(25, 0, false, 97, 97, 521));
    assert_eq!(mode_canonical_f8((-0.0f64).to_bits()), 0.0f64.to_bits());
    assert_eq!(osa_prop(0.5, 5, 2, false), 0.0);
    assert_eq!(osa_lerp(10.0, 20.0, 0.25, false), 12.5);

    struct MockModeHost;
    impl ModeHost for MockModeHost {
        fn pair_hash(&mut self, sid: u32, val: u64) -> Result<u32, SiftError> {
            Ok((sid.wrapping_mul(31)) ^ (val as u32))
        }
        fn same_value(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
            Ok(a == b)
        }
        fn cmp_value(&mut self, a: u64, b: u64) -> Result<i32, SiftError> {
            Ok(a.cmp(&b) as i32)
        }
        fn copy_value(&mut self, v: u64) -> Result<u64, SiftError> {
            Ok(v)
        }
        fn cx_mem_bytes(&mut self) -> Result<u64, SiftError> {
            Ok(0)
        }
        fn check_interrupts(&mut self) -> Result<(), SiftError> {
            Ok(())
        }
        fn spill_entry(&mut self, _sid: u32, _value: u64, _count: i64) -> Result<(), SiftError> {
            Ok(())
        }
        fn keep_result(&mut self, _sid: u32, _value: u64) -> Result<(), SiftError> {
            Ok(())
        }
    }

    let mut host = MockModeHost;
    let mut tbl = ModeTable::new(1024);
    assert!(tbl.count_pair(&mut host, 0, 10, 2).unwrap());
    assert!(tbl.count_pair(&mut host, 0, 20, 5).unwrap());
    assert!(tbl.count_pair(&mut host, 0, 10, 4).unwrap());
    assert_eq!(tbl.len(), 2);

    let mut ship = OsaShipState::new(3);
    assert!(ship.note_pair_start(1));
    assert!(!ship.note_pair_start(1));
    ship.set_pos(1, 2, 128, None);
    assert_eq!(ship.get_pos(1), (2, 128, 2));
    assert_eq!(ship.get_pos(0), (0, 0, 0));

    assert!(group_order_column_spread_ok(100.0, 1000.0));
    assert!(group_order_sweep_eligible(
        1, 1, true, false, false, 0, 0, 2, false, 5000.0, 64.0, 100.0
    ));
    let mut out_att = [0i16; 2];
    group_order_sort_attnos(2, &[false, true], &[0, 1], &mut out_att);
    assert_eq!(out_att, [1, 3]);
    assert!(group_order_explain_text(10, 2, 3, 1).contains("10 groups"));
}

#[test]
fn spec_pack_col_and_bin_roundtrip() {
    let col = SpecCol {
        attno: 7,
        typid: 23,
        scale: 2,
        src: 1,
        dim: 0,
        slot: 3,
        derive: 0,
        jmember: 0,
        jsonb_cast: false,
        jint: false,
        ..SpecCol::default()
    };
    let mut ints = Vec::new();
    pack_col(&col, &mut ints);
    let mut at = 0;
    let col2 = unpack_col(&ints, &mut at);
    assert_eq!(
        (col2.attno, col2.typid, col2.scale, col2.slot),
        (7, 23, 2, 3)
    );

    let bin = SpecBin {
        key: 1,
        stride_us: 3600,
        origin: 0,
        date_source: false,
        out_date: false,
        status: 1,
    };
    ints.clear();
    pack_bin(&bin, &mut ints);
    at = 0;
    let bin2 = unpack_bin(&ints, &mut at);
    assert_eq!((bin2.key, bin2.stride_us, bin2.status), (1, 3600, 1));
}

#[test]
fn src_fold_state_and_raise_priority() {
    let mut sf = SrcFoldState::new();
    let (s0, n0) = sf
        .add_or_find_col(1, 0, 1, false, 0, 1, false, false, false, false, 0)
        .unwrap();
    assert!(n0);
    assert_eq!(s0, 0);
    let (s0_dup, n0_dup) = sf
        .add_or_find_col(1, 0, 1, true, 1, 1, false, false, true, false, 1)
        .unwrap();
    assert!(!n0_dup);
    assert_eq!(s0_dup, 0);
    let (s1, n1) = sf
        .add_or_find_col(2, 0, 1, false, 1, 2, false, false, true, false, 1)
        .unwrap();
    assert!(n1);
    assert_eq!(s1, 1);
    assert!(sf.any_gated());
    assert_eq!(sf.raise_kind(1), FoldRaiseKind::Gated);
    let mut stats = [10u64; 10];
    let cur = [15u64; 10];
    sf.add_gran_deltas(&mut stats, &cur);
    assert_eq!(stats[0], 25);
    sf.add_gran_deltas(&mut stats, &[18u64; 10]);
    assert_eq!(stats[0], 28);
}

#[test]
fn qual_contains_and_vexpr_ext_ops() {
    assert_eq!(
        format_leaf_path("doc", &["a", "b"]).as_deref(),
        Some("doc.a.b")
    );
    assert!(leaf_int_in_range(2, 100));
    assert!(!leaf_int_in_range(2, 40_000));
    assert!(float_int_eligible(true, false, 3, 1, 100, 100));
    assert!(!float_int_eligible(true, false, 3, 1, 100, 1i64 << 54));
    assert_eq!(
        classify_scalar_lower(1, 4, 9, true, false, 1, 100, false, 0),
        ScalarLowerAction::StringText
    );
    let arms = plan_path_exists_arms(b's', false, 4, 9, false, 0).expect("arms");
    assert_eq!(arms.len(), 4);
    assert_eq!(
        classify_null_test_fold(true, true, false, 0, true),
        NullFoldAction::ConstTrue
    );

    assert_eq!(classify_ext_op("||"), ExtOpKind::Concat);
    assert_eq!(classify_ext_op("->>"), ExtOpKind::JsonbText);
    assert_eq!(
        classify_ext_op("!~*"),
        ExtOpKind::Match {
            rx: true,
            ic: true,
            neg: true
        }
    );
    assert_eq!(classify_ext_func("lower", 1, false), ExtFuncKind::Lower);
    assert_eq!(classify_ext_func("substr", 3, false), ExtFuncKind::Substr);
    assert!(cmp_op_holds(0, 0));
    assert!(!cmp_op_holds(1, 0));
    assert!(has_high_byte(b"caf\xc3\xa9"));
    assert!(!has_high_byte(b"hello"));
    let mut dst = [0u8; 5];
    fold_ascii_case(b"AbC1!", &mut dst, true);
    assert_eq!(&dst, b"ABC1!");
}

#[test]
fn col_names_orch_rewrites() {
    let chg = NameChange {
        kind: NAME_TABLE,
        relid: 42,
        from_schema: "public",
        from: "old_tbl",
        to_schema: "public",
        to: "new_tbl",
    };
    let mut conn = [ConnItem {
        fk: "org_id".to_owned(),
        parent_schema: Some("public".to_owned()),
        parent_table: "old_tbl".to_owned(),
        parent_key: "id".to_owned(),
    }];
    let res = rewrite_connect(
        false,
        &mut conn,
        10,
        "public",
        &chg,
        &mut |_s, name| if name == "old_tbl" { 42 } else { 0 },
        &mut |id: &str| id.to_owned(),
    );
    assert_eq!(res.as_deref(), Some("org_id -> public.new_tbl(id)"));

    let mut scope = [ScopeItem {
        key_name: "k".to_owned(),
        fk: "m".to_owned(),
        rel: ScopeRelRef {
            schema: None,
            name: "old_tbl".to_owned(),
            a: "a".to_owned(),
            b: Some("b".to_owned()),
            index_name: None,
        },
        joined: None,
        via: None,
        cols: Vec::new(),
        max_multiplicity: 0.0,
    }];
    let sres = rewrite_scope(
        &mut scope,
        10,
        "public",
        &chg,
        &mut |_s, name| if name == "old_tbl" { 42 } else { 0 },
        &mut |id: &str| id.to_owned(),
    );
    assert_eq!(sres.as_deref(), Some("k: m -> new_tbl(a, b)"));

    let mut rel = ScopeRelRef {
        schema: None,
        name: "old_tbl".to_owned(),
        a: "a".to_owned(),
        b: Some("b".to_owned()),
        index_name: None,
    };
    let mut jn = None;
    let mut va = None;
    let pres = rewrite_pairs(
        &mut rel,
        &mut jn,
        &mut va,
        10,
        "public",
        &chg,
        &mut |_s, name| if name == "old_tbl" { 42 } else { 0 },
        &mut |id: &str| id.to_owned(),
    );
    assert_eq!(pres.as_deref(), Some("new_tbl(a, b)"));
}

#[test]
fn memtrack_telemetry_and_leak_helpers() {
    let mut k = MemKinds::default();
    k.add("a", 10);
    k.add("b", 50);
    k.add("a", 20);
    assert_eq!(k.format_top(), "\"b\" 50 in 1, \"a\" 30 in 2");

    let mut tr = MemTrace::default();
    for i in 0..300 {
        let mut s = MemKinds::default();
        s.add("x", i);
        tr.record(&s);
    }
    assert!(tr.samples.len() <= 256);
    assert!(tr.stride >= 2);

    let mut tel = MemTelemetry::default();
    tel.record_begin("s", 1000, Some("p"));
    tel.record_note("s", 400, 1000, Some(&k), true, true);
    assert_eq!(tel.marks[0].peak, 400);
    assert!(assert_limit_bytes("x", 1000, 1.0) >= 1000);

    assert_eq!(
        parse_rss_anon_kb(b"VmPeak:\t123 kB\nRssAnon:\t  4567 kB\nRssFile:\t1 kB\n"),
        4567
    );
    assert_eq!(parse_rss_anon_kb(b"no match here"), 0);
    assert_eq!(classify_leak_kind("buffer"), 1);
    assert_eq!(classify_leak_kind("malloc"), 11);
    assert_eq!(classify_leak_kind("unknown"), 0);
}

#[test]
fn expr_plan_walkers_and_rewrites() {
    struct MockPlanHost;
    impl ExprPlanHost for MockPlanHost {
        fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
            Ok(match n {
                1 => TAG_PARAM,
                2 => TAG_CASEEXPR,
                3 | 4 => TAG_CONST,
                5 => TAG_OPEXPR,
                _ => 0,
            })
        }
        fn peel(&self, n: u64) -> Result<u64, SiftError> {
            Ok(n)
        }
        fn list_len(&self, l: u64) -> Result<usize, SiftError> {
            Ok(match l {
                20 => 1,
                50 => 2,
                _ => 0,
            })
        }
        fn list_nth(&self, l: u64, idx: usize) -> Result<u64, SiftError> {
            Ok(match (l, idx) {
                (20, 0) => 21,
                (50, 0) => 99,
                (50, 1) => 4,
                _ => 0,
            })
        }
        fn expr_type(&self, _n: u64) -> Result<u32, SiftError> {
            Ok(23)
        }
        fn base_type(&self, t: u32) -> Result<u32, SiftError> {
            Ok(t)
        }
        fn children(&self, _n: u64) -> Result<Vec<u64>, SiftError> {
            Ok(Vec::new())
        }
        fn var_info(&self, _v: u64) -> Result<(u32, i16, u32), SiftError> {
            Ok((1, 1, 0))
        }
        fn const_info(&self, c: u64) -> Result<(u32, bool, i64), SiftError> {
            Ok(if c == 3 {
                (23, false, 1)
            } else {
                (23, false, 0)
            })
        }
        fn param_info(&self, _p: u64) -> Result<(u32, i32), SiftError> {
            Ok((1, 7))
        }
        fn op_info(&self, _o: u64) -> Result<(u32, u64), SiftError> {
            Ok((F_DATE_PLI, 50))
        }
        fn func_info(&self, _f: u64) -> Result<(u32, u64), SiftError> {
            Ok((0, 0))
        }
        fn case_info(&self, _ce: u64) -> Result<(u64, u64, u64), SiftError> {
            Ok((0, 20, 4))
        }
        fn casewhen_info(&self, _cw: u64) -> Result<(u64, u64), SiftError> {
            Ok((77, 3))
        }
        fn coalesce_info(&self, _ce: u64) -> Result<(u64, u32), SiftError> {
            Ok((0, 0))
        }
        fn relabel_info(&self, _rl: u64) -> Result<(u64, u32), SiftError> {
            Ok((0, 0))
        }
        fn is_zero_interval(&self, _c: u64) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn volatile_or_srf(&self, _n: u64) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn initplan_ok(&self, _r: u64, _p: u64) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn lut_subplan_ok(&self, _r: u64, _sp: u64) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn subplan_param_ids(&self, _sp: u64) -> Result<Vec<i32>, SiftError> {
            Ok(Vec::new())
        }
        fn subplan_cache_ok(&self, _ps: u64, _sp: u64) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn coal_const_val(&self, _c: u64, _detoast: bool) -> Result<u64, SiftError> {
            Ok(0)
        }
        fn is_parallel_safe(&self, _r: u64, _n: u64) -> Result<bool, SiftError> {
            Ok(true)
        }
    }

    assert!(run_pgexpr_exec(&MockPlanHost, 1).unwrap());
    assert_eq!(
        run_case_count_pred(&MockPlanHost, 2, true).unwrap(),
        Some((77, 3))
    );
    assert_eq!(run_strip_zero_interval(&MockPlanHost, 5).unwrap(), 99);
}

#[test]
fn spool_stream_and_cpu_policy() {
    assert_eq!(spool_arena_size(32, 20_000), 32 + 2 * SPOOL_BLOCK_BYTES);
    assert_eq!(spool_resident_bytes(0), 0);
    assert_eq!(spool_resident_bytes(1), SPOOL_BLOCK_BYTES);

    let p = plan_local_write(8192, 0, true, 1024, 0, 0, 500);
    assert_eq!(p.to_mem, 500);
    assert_eq!(p.grow_cap, 512);
    assert_eq!(p.pool_delta, 512);

    let st = plan_shared_write_step(0, 2, 100);
    assert!(st.need_alloc && !st.stop && st.chunk_len == 100);

    let rp = plan_spool_read(10, 50, 100, 40, true);
    assert!(rp.ok);
    assert_eq!(
        (rp.buf_off, rp.buf_len, rp.arena_len, rp.file_len),
        (10, 30, 0, 20)
    );
    assert!(!plan_spool_read(90, 20, 100, 40, true).ok);

    assert_eq!(plan_spool_seek(10, 10, 100, 40, true), SeekAction::Noop);
    assert_eq!(
        plan_spool_seek(50, 10, 100, 40, true),
        SeekAction::FileSeek(10)
    );
    assert_eq!(
        plan_spool_seek(5, 10, 100, 40, false),
        SeekAction::RewindAndSkip(5)
    );
    assert_eq!(
        plan_spool_seek(200, 10, 100, 40, false),
        SeekAction::OutOfBounds
    );

    assert_eq!(stream_align_step(1, 8, 8160, 24), (7, true));
    let mut dst = [0u32; 3];
    stream_narrow_u64_to_u32(&[1, 2, 3], &mut dst);
    assert_eq!(dst, [1, 2, 3]);

    assert!(cpu_pdep_is_slow(0x0080_0F00));
    assert!(!cpu_pdep_is_slow(0x00A0_0F00));
    assert_eq!(cpu_level_from_flags(0x0001 | 0x0002 | 0x0008, false), 1);
    assert_eq!(cpu_parse_level(Some("avx2"), false), 1);
    assert_eq!(cpu_parse_level(Some("neon"), false), 2);
    assert_eq!(cpu_parse_level(None, true), 1);
    assert_eq!(cpu_parse_level(Some("bogus"), false), -1);
}
