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
    fuse_probe_recordset_leaves, fuse_run_arm_ok, fuse_run_const_params, fuse_run_plan_paths,
    fuse_scan_casts,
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
