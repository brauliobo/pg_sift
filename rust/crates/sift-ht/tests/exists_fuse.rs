//! Unit tests for the safe Rust modules in `sift-ht`:
//! `exists_plan`, `exists_driver`, `fuse_safety`, and `fuse_plan`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use sift_host::SiftError;
use sift_ht::exists_driver::{
    EX_REFUSE_MAX_DIMS, ExClauseMeta, ExExtendMeta, ExMainDimsMeta, ExPtr, ExRelClauses, ExSubMeta,
    ExTestDimPost, ExistsPlanHost, ex_run_extend, ex_run_main_unique,
};
use sift_ht::exists_plan::{
    EX_J_INNER_EQUI, EX_J_LEFT_EQUI, EX_J_RANGE_SMALL, EX_J_RIGHT_EQUI, EX_JQ_KEEP, EX_JQ_REJECT,
    EX_JQ_SKIP, EX_REL_FUNC, EX_REL_LAT_SUBQ, EX_REL_PLAIN, ExDateRangeIr, ExEcIr, ExMainDimIr,
    ExProbeVarIr, ExRelIr, ExSjIr, ExTestDimIr, ExTestKeyIr, ex_classify_sub_rels,
    ex_disjoint_date_ranges, ex_extend_precheck, ex_join_clause_ok, ex_main_unique,
    ex_plain_sub_ok, ex_route_join_qual, ex_sub_counts_check, ex_validate_test_dims,
};
use sift_ht::fuse_plan::{
    FPF_HAS_PART_PRUNE, FPF_IS_JOIN_FULL, FPF_SELF_UNSAFE, FPK_APPEND, FPK_CTE_SCAN, FPK_HASHJOIN,
    FPK_MATERIAL, FPK_RESULT, FPK_SCAN_BASIC, FPK_SINGLE_CHILD, FusePlanHost, FusePlanWalker,
    InitPlanView, PlanId, PlanNodeView, fuse_index_meta_raises, fuse_win_op_raises,
};
use sift_ht::fuse_safety::{
    FS_AGG_SUM, FS_E_EACH, FS_E_RECORDSET, FS_OID_FLOAT8, FS_OID_NUMERIC, FS_OID_TEXT,
    FS_PATHS_DONE, FS_PATHS_EXACT_OK, FS_PATHS_F8_BOUNDED, FS_RAISE_DATE, FS_RAISE_OVF,
    FS_RAISE_UNNEST, FS_SRC_ELEM, FS_V_CAST, FuseAggIr, FuseBoundsState, FuseColIr, FuseElemIr,
    FuseSafetyHost, FuseSourceBoundsOut, FuseSpecSummary, fuse_cursor_exec_check,
    fuse_gen_agg_raises, fuse_probe_recordset_leaves, fuse_run_arm_ok, fuse_run_const_params,
    fuse_run_plan_paths, fuse_scan_casts,
};

#[test]
fn test_exists_plan_and_driver() {
    assert!(ex_join_clause_ok(true, true, false, true, false));
    assert!(!ex_join_clause_ok(true, true, true, true, false));
    assert!(ex_plain_sub_ok(
        true,
        false,
        &[ExEcIr {
            has_const: false,
            nmembers: 2,
            nsources: 1,
            all_sources_have_plain: true
        }]
    ));
    assert!(!ex_plain_sub_ok(
        true,
        false,
        &[ExEcIr {
            has_const: false,
            nmembers: 2,
            nsources: 1,
            all_sources_have_plain: false
        }]
    ));

    let (el, lats, lefts) = ex_classify_sub_rels(
        &[
            ExRelIr {
                relid: 1,
                kind: EX_REL_FUNC,
            },
            ExRelIr {
                relid: 2,
                kind: EX_REL_LAT_SUBQ,
            },
            ExRelIr {
                relid: 3,
                kind: EX_REL_PLAIN,
            },
        ],
        &[ExSjIr {
            is_left: true,
            rh_singleton: true,
            commute_empty: true,
            rh_relid: 2,
        }],
        4,
    )
    .unwrap();
    assert_eq!(el, 1);
    assert_eq!(lats, vec![2, 3]);
    assert!(lefts[2] && !lefts[3]);

    assert!(ex_extend_precheck(
        true, true, false, true, false, false, true, 1, true, true, false, true, false, false
    ));
    assert_eq!(ex_sub_counts_check(true, 15, 2), 2);
    assert_eq!(ex_route_join_qual(false, false, false), EX_JQ_REJECT);
    assert_eq!(ex_route_join_qual(true, true, true), EX_JQ_SKIP);
    assert_eq!(ex_route_join_qual(true, false, false), EX_JQ_KEEP);

    assert!(ex_validate_test_dims(
        1,
        10,
        2,
        2,
        false,
        &[ExTestDimIr {
            dim_idx: 2,
            mode: EX_J_INNER_EQUI,
            ranked: false,
            on_ok: true,
            key_off: 0,
            key_len: 1
        }],
        &[ExTestKeyIr {
            has_probe: true,
            kexpr_ok: true,
            probe_expr_ok: true,
            var_off: 0,
            var_len: 1
        }],
        &[ExProbeVarIr {
            varno: 10,
            varattno: 1,
            varlevelsup: 0,
            role: -1
        }],
    ));

    assert!(ex_disjoint_date_ranges(&[
        ExDateRangeIr {
            empty: false,
            lo_inf: false,
            lo_inc: true,
            hi_inf: false,
            hi_inc: false,
            lo: 1,
            hi: 10
        },
        ExDateRangeIr {
            empty: false,
            lo_inf: false,
            lo_inc: true,
            hi_inf: false,
            hi_inc: false,
            lo: 10,
            hi: 20
        },
    ]));
    assert!(!ex_disjoint_date_ranges(&[
        ExDateRangeIr {
            empty: false,
            lo_inf: false,
            lo_inc: true,
            hi_inf: false,
            hi_inc: true,
            lo: 1,
            hi: 10
        },
        ExDateRangeIr {
            empty: false,
            lo_inf: false,
            lo_inc: true,
            hi_inf: false,
            hi_inc: false,
            lo: 10,
            hi: 20
        },
    ]));

    assert!(ex_main_unique(
        true,
        &[
            ExMainDimIr {
                mode: EX_J_RANGE_SMALL,
                nkeys: 1,
                singleton: true,
                range_disjoint: true,
                ..ExMainDimIr::default()
            },
            ExMainDimIr {
                mode: EX_J_LEFT_EQUI,
                nkeys: 1,
                singleton: true,
                rel_unique: true,
                ..ExMainDimIr::default()
            },
            ExMainDimIr {
                mode: EX_J_RIGHT_EQUI,
                ..ExMainDimIr::default()
            },
        ]
    ));

    struct MockExHost {
        refused: Vec<u8>,
    }
    impl ExistsPlanHost for MockExHost {
        fn extend_meta(&mut self, _is_td: bool) -> Result<ExExtendMeta, SiftError> {
            Ok(ExExtendMeta {
                has_sp: true,
                sh_has_elem: true,
                args_match: true,
                plan_id: 1,
                has_ri: true,
                ri_pushed: true,
                ri_outer_empty: true,
                sh_nd: 16,
                ..ExExtendMeta::default()
            })
        }
        fn sub_meta(&mut self, _plan_id: i32) -> Result<ExSubMeta, SiftError> {
            Ok(ExSubMeta {
                query_ok: true,
                max_relid: 3,
                rels: vec![
                    ExRelIr {
                        relid: 1,
                        kind: EX_REL_FUNC,
                    },
                    ExRelIr {
                        relid: 2,
                        kind: EX_REL_LAT_SUBQ,
                    },
                ],
                ..ExSubMeta::default()
            })
        }
        fn init_elem_and_map(&mut self, _: bool, _: u32, _: &[u32]) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn elem_base_quals(&mut self, _: bool, _: u32) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn rel_join_quals(
            &mut self,
            _: u32,
            _: &[u32],
            _: &[bool],
        ) -> Result<Vec<ExClauseMeta>, SiftError> {
            Ok(Vec::new())
        }
        fn push_root_resid(&mut self, _: bool, _: ExPtr) -> Result<bool, SiftError> {
            Ok(true)
        }
        fn rel_on_and_base_clauses(&mut self, _: u32, _: bool) -> Result<ExRelClauses, SiftError> {
            Ok((Vec::new(), Vec::new(), Vec::new()))
        }
        fn add_one_dim(
            &mut self,
            _: bool,
            _: u32,
            _: bool,
            _: bool,
            _: i32,
            _: &[ExPtr],
            _: &[ExPtr],
        ) -> Result<u8, SiftError> {
            Ok(0)
        }
        fn test_dim_post_data(&mut self) -> Result<ExTestDimPost, SiftError> {
            Ok(ExTestDimPost::default())
        }
        fn refuse(&mut self, code: u8) -> Result<(), SiftError> {
            self.refused.push(code);
            Ok(())
        }
        fn main_dims_meta(&mut self) -> Result<ExMainDimsMeta, SiftError> {
            Ok((true, Vec::new()))
        }
        fn split_precheck_and_run(&mut self) -> Result<bool, SiftError> {
            Ok(false)
        }
    }
    let mut mh = MockExHost {
        refused: Vec::new(),
    };
    assert!(!ex_run_extend(&mut mh, true).unwrap());
    assert_eq!(mh.refused, vec![EX_REFUSE_MAX_DIMS]);
    assert!(ex_run_main_unique(&mut mh).unwrap());
}

#[test]
fn test_fuse_safety_and_plan_walker() {
    let scan = fuse_scan_casts(
        &[FuseColIr {
            jleaf: 5,
            typid: FS_OID_FLOAT8,
            ..FuseColIr::default()
        }],
        &[FuseElemIr {
            fn_kind: FS_E_EACH,
            vread: FS_V_CAST,
            group_leaf: 10,
            ncols: 2,
            col_leaf: [11, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            col_type: [
                FS_OID_TEXT,
                FS_OID_FLOAT8,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ],
            ..FuseElemIr::default()
        }],
    );
    assert!(scan.ok && scan.col_f8);
    assert_eq!(scan.f8_leaves, vec![4, 12]);
    assert_eq!(scan.exact_leaves, vec![10, 12]);

    let mut st = FuseBoundsState::fresh(true, true, false);
    st.apply_source(true, true, true, true, true, true);
    let fl = st.pack_flags();
    assert_eq!(fl, FS_PATHS_DONE | FS_PATHS_F8_BOUNDED | FS_PATHS_EXACT_OK);

    let el = FuseElemIr {
        fn_kind: FS_E_RECORDSET,
        group_leaf: 3,
        ncols: 1,
        col_leaf: [4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        col_type: [FS_OID_FLOAT8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        ..FuseElemIr::default()
    };
    assert_eq!(
        fuse_probe_recordset_leaves(true, &el, &el),
        Some(vec![3, 4])
    );
    assert!(fuse_cursor_exec_check(
        false, false, true, true, true, false, false
    ));
    assert!(!fuse_gen_agg_raises(false, false, true, true, 0.5, true));
    assert!(fuse_gen_agg_raises(false, false, true, true, 1.5, true));

    struct MockFuseHost;
    impl FuseSafetyHost for MockFuseHost {
        fn spec_summary(&mut self, _: bool) -> Result<FuseSpecSummary, SiftError> {
            Ok(FuseSpecSummary {
                date_range_raises: true,
                has_ext: true,
                unnest: true,
                relid_valid: true,
                has_ops: true,
                has_planned: true,
                ..FuseSpecSummary::default()
            })
        }
        fn spec_cols(&mut self, _: bool) -> Result<Vec<FuseColIr>, SiftError> {
            Ok(Vec::new())
        }
        fn spec_aggs(&mut self) -> Result<Vec<FuseAggIr>, SiftError> {
            Ok(vec![FuseAggIr {
                arg_typid: FS_OID_NUMERIC,
                base_kind: FS_AGG_SUM,
                kind: FS_AGG_SUM,
                arg_src: FS_SRC_ELEM,
                ..FuseAggIr::default()
            }])
        }
        fn spec_elems(&mut self) -> Result<Vec<FuseElemIr>, SiftError> {
            Ok(vec![FuseElemIr {
                fn_kind: FS_E_RECORDSET,
                group_leaf: 2,
                ncols: 0,
                ..FuseElemIr::default()
            }])
        }
        fn check_source_bounds(
            &mut self,
            _: i32,
            _: &[i32],
            _: &[i32],
            _: bool,
        ) -> Result<FuseSourceBoundsOut, SiftError> {
            Ok(FuseSourceBoundsOut {
                has_f8_hook: true,
                f8_ok: true,
                exact_ok: false,
                plan_not_cheap: false,
            })
        }
        fn exec_unconditional(&mut self, mask: u8, _: bool) -> Result<bool, SiftError> {
            Ok(mask == (FS_RAISE_DATE | FS_RAISE_OVF | FS_RAISE_UNNEST) || mask == 0)
        }
        fn probe_recordset_pair(&mut self) -> Result<Option<(FuseElemIr, FuseElemIr)>, SiftError> {
            Ok(None)
        }
        fn probe_recordset_exact(&mut self, _: &[i32]) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn const_param_sets(
            &mut self,
        ) -> Result<(Vec<u32>, Vec<Vec<u32>>, Vec<Vec<u32>>), SiftError> {
            Ok((vec![2], vec![vec![], vec![1]], vec![vec![1], vec![2]]))
        }
    }
    let mut fh = MockFuseHost;
    assert_ne!(fuse_run_plan_paths(&mut fh).unwrap() & FS_PATHS_DONE, 0);
    let (ok, mask) = fuse_run_arm_ok(&mut fh, 1).unwrap();
    assert!(ok && mask == (FS_RAISE_DATE | FS_RAISE_OVF | FS_RAISE_UNNEST));
    assert!(fuse_run_const_params(&mut fh, true, true).unwrap());

    assert!(!fuse_win_op_raises(97, 65));
    assert!(fuse_win_op_raises(20000, 65));
    assert!(!fuse_index_meta_raises(
        true,
        false,
        403,
        false,
        false,
        1,
        1,
        &[1978],
        &[false]
    ));

    struct MockPlanHost {
        nodes: BTreeMap<u64, PlanNodeView>,
        lists: BTreeMap<u64, Vec<PlanId>>,
        ctes: BTreeMap<i32, PlanId>,
    }
    impl FusePlanHost for MockPlanHost {
        fn inspect_plan(
            &mut self,
            plan: PlanId,
            _: bool,
            _: bool,
        ) -> Result<PlanNodeView, SiftError> {
            Ok(self.nodes.get(&plan.0).copied().unwrap_or_default())
        }
        fn inspect_init(&mut self, _: PlanId, _: usize) -> Result<InitPlanView, SiftError> {
            Ok(InitPlanView::default())
        }
        fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError> {
            Ok(self
                .lists
                .get(&list.0)
                .and_then(|v| v.get(idx))
                .copied()
                .unwrap_or(PlanId(0)))
        }
        fn cte_subplan(&mut self, cte_id: i32) -> Result<PlanId, SiftError> {
            Ok(self.ctes.get(&cte_id).copied().unwrap_or(PlanId(0)))
        }
        fn custom_spec_raises(&mut self, _: PlanId, _: u8) -> Result<(bool, bool), SiftError> {
            Ok((false, true))
        }
        fn two_level_raises(&mut self, _: PlanId, _: u8, _: i32) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn agg_chain_sort_cols_bad(&mut self, _: PlanId, _: PlanId) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn probe_spec_raises(&mut self, _: PlanId) -> Result<bool, SiftError> {
            Ok(false)
        }
    }
    let mut ph = MockPlanHost {
        nodes: BTreeMap::new(),
        lists: BTreeMap::new(),
        ctes: BTreeMap::new(),
    };
    ph.nodes.insert(
        1,
        PlanNodeView {
            kind: FPK_HASHJOIN,
            flags: FPF_IS_JOIN_FULL,
            left: PlanId(2),
            right: PlanId(3),
            ..PlanNodeView::default()
        },
    );
    ph.nodes.insert(
        2,
        PlanNodeView {
            kind: FPK_MATERIAL,
            left: PlanId(4),
            ..PlanNodeView::default()
        },
    );
    ph.nodes.insert(
        3,
        PlanNodeView {
            kind: FPK_CTE_SCAN,
            cte_id: 1,
            ..PlanNodeView::default()
        },
    );
    ph.nodes.insert(
        4,
        PlanNodeView {
            kind: FPK_SCAN_BASIC,
            ..PlanNodeView::default()
        },
    );
    ph.nodes.insert(
        5,
        PlanNodeView {
            kind: FPK_APPEND,
            flags: FPF_HAS_PART_PRUNE,
            ..PlanNodeView::default()
        },
    );
    ph.nodes.insert(
        6,
        PlanNodeView {
            kind: FPK_RESULT,
            left: PlanId(7),
            ..PlanNodeView::default()
        },
    );
    ph.nodes.insert(
        7,
        PlanNodeView {
            kind: FPK_SINGLE_CHILD,
            flags: FPF_SELF_UNSAFE,
            ..PlanNodeView::default()
        },
    );
    ph.ctes.insert(1, PlanId(4));
    let mut w = FusePlanWalker::new(1, false, false);
    assert!(!w.plan_may_raise(&mut ph, PlanId(1), 0).unwrap());
    assert!(
        w.plan_exec_unconditional(&mut ph, PlanId(1), PlanId(4), 1, true)
            .unwrap()
    );
    assert!(w.plan_may_raise(&mut ph, PlanId(5), 0).unwrap());
    assert!(w.plan_may_raise(&mut ph, PlanId(6), 0).unwrap());
    // CTE cycle detection must return raises=true without infinite recursion.
    ph.ctes.insert(1, PlanId(3));
    let mut wc = FusePlanWalker::new(0, false, false);
    assert!(wc.plan_may_raise(&mut ph, PlanId(3), 0).unwrap());
}
