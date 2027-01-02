#![cfg(all(feature = "host-pg", feature = "testing"))]

use sift_pg_agg_plan::plan::dim::lateral_memo::lat_memo_with_reg;

#[test]
fn nested_planning_can_reset_the_outer_memo() {
    lat_memo_with_reg(|reg| {
        reg.note_dim_plan();
        lat_memo_with_reg(|nested| {
            nested.remove_glob(42);
            nested.note_keyed_hit();
        });
        assert_eq!(reg.take_stats(true), (1, 0, 0, 1));
    });
}

use sift_agg_vexpr::ast_bridge::{AstBridgeOp, AstRpcTransport};
use sift_agg_vexpr::lateral_memo::{
    KeyedMemoEntry, LatKeyedPlanSnap, LateralMemoHost, MemoPlanKeyedArgs, memo_plan_keyed,
};
use sift_host::SiftError;

struct Planner {
    reset: bool,
}

impl AstRpcTransport for Planner {
    fn rpc_call(&mut self, op: u32, _: u64, _: u64, _: u64) -> Result<[u64; 8], SiftError> {
        assert_eq!(op, AstBridgeOp::QueryMeta as u32);
        Ok([0; 8])
    }
}

impl LateralMemoHost for Planner {
    fn root_glob_cxt(&mut self, _: u64) -> Result<(u64, u64), SiftError> {
        Ok((42, 1))
    }
    fn register_glob_cb(&mut self, _: u64, _: u64) -> Result<(), SiftError> {
        Ok(())
    }
    fn root_parent(&mut self, _: u64) -> Result<u64, SiftError> {
        unreachable!()
    }
    fn cte_plan_id(&mut self, _: u64, _: u64) -> Result<u64, SiftError> {
        unreachable!()
    }
    fn bms_equal(&mut self, _: u64, _: u64) -> Result<bool, SiftError> {
        unreachable!()
    }
    fn bms_is_subset(&mut self, _: u64, _: u64) -> Result<bool, SiftError> {
        unreachable!()
    }
    fn call_superset(&mut self, _: u64, _: u64, _: u64) -> Result<u64, SiftError> {
        unreachable!()
    }
    fn copy_in_cxt(&mut self, _: u64, _: u64, _: u64) -> Result<(u64, u64), SiftError> {
        panic!("unexpected publication")
    }
    fn rtf_has_deferred_loc(&mut self, _: u64) -> Result<bool, SiftError> {
        unreachable!()
    }
    fn path_has_func_scan(&mut self, _: u64) -> Result<bool, SiftError> {
        unreachable!()
    }
    fn copy_obj(&mut self, node: u64) -> Result<u64, SiftError> {
        Ok(node)
    }
    fn fits_one_place(&mut self, _: u64) -> Result<bool, SiftError> {
        unreachable!()
    }
    fn fence_deferred_keys_on(&mut self, _: u64) -> Result<bool, SiftError> {
        unreachable!()
    }
    fn plan_keyed_once(&mut self, _: u64, _: u64, _: u64) -> Result<(bool, LatKeyedPlanSnap), SiftError> {
        if !self.reset {
            lat_memo_with_reg(|reg| {
                reg.ensure_glob(42).0.push_keyed(KeyedMemoEntry {
                    kq: 2,
                    attrs: 0,
                    cte_plans: Vec::new(),
                    ok: true,
                    plan: Default::default(),
                })
            });
            return Err(SiftError::invariant("planning failed"));
        }
        lat_memo_with_reg(|reg| {
            reg.remove_glob(42);
            assert!(reg.ensure_glob(42).1);
        });
        Ok((true, LatKeyedPlanSnap { planned: 12, ..Default::default() }))
    }
}

#[test]
fn reset_or_error_does_not_publish_a_keyed_plan() {
    lat_memo_with_reg(|reg| {
        for reset in [false, true] {
            let args = MemoPlanKeyedArgs { reg, root: 1, kq: 2, keys: 3, attrs: 0, entry: 4, build_sup: 0, sup_arg: 0 };
            let result = memo_plan_keyed(args, &mut Planner { reset });
            if reset {
                assert!(matches!(result, Ok((false, _))));
            } else {
                assert!(result.is_err());
            }
            assert!(reg.ensure_glob(42).0.keyed().is_empty());
            reg.remove_glob(42);
        }
    });
}
