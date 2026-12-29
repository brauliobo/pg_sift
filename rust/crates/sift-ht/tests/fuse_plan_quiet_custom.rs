use sift_host::SiftError;
use sift_ht::fuse_plan::{
    FPF_IS_QUIET_CUSTOM, FPF_SELF_UNSAFE, FPK_CUSTOM_SCAN, FPK_SCAN_BASIC, FusePlanHost,
    FusePlanWalker, InitPlanView, PlanId, PlanNodeView,
};
use std::collections::BTreeMap;

struct MockHost {
    nodes: BTreeMap<u64, PlanNodeView>,
    lists: BTreeMap<u64, Vec<PlanId>>,
}

impl MockHost {
    fn add_custom_with_child(
        &mut self,
        custom_id: u64,
        custom_flags: u32,
        list_id: u64,
        child_id: u64,
        child_flags: u32,
    ) {
        self.nodes.insert(
            child_id,
            PlanNodeView {
                kind: FPK_SCAN_BASIC,
                flags: child_flags,
                ..Default::default()
            },
        );
        self.lists.insert(list_id, vec![PlanId(child_id)]);
        self.nodes.insert(
            custom_id,
            PlanNodeView {
                kind: FPK_CUSTOM_SCAN,
                flags: custom_flags,
                list: PlanId(list_id),
                list_len: 1,
                ..Default::default()
            },
        );
    }
}

impl FusePlanHost for MockHost {
    fn inspect_plan(
        &mut self,
        plan: PlanId,
        _reject_volatile: bool,
        _allow_cte_subplan: bool,
    ) -> Result<PlanNodeView, SiftError> {
        Ok(self.nodes.get(&plan.0).copied().unwrap_or_default())
    }
    fn inspect_init(&mut self, _list: PlanId, _idx: usize) -> Result<InitPlanView, SiftError> {
        Ok(InitPlanView::default())
    }
    fn list_plan(&mut self, list: PlanId, idx: usize) -> Result<PlanId, SiftError> {
        Ok(self.lists[&list.0][idx])
    }
    fn cte_subplan(&mut self, _cte_id: i32) -> Result<PlanId, SiftError> {
        Ok(PlanId(0))
    }
    fn custom_spec_raises(
        &mut self,
        _plan: PlanId,
        _target_mask: u8,
    ) -> Result<(bool, bool), SiftError> {
        Ok((false, false))
    }
    fn two_level_raises(
        &mut self,
        _plan: PlanId,
        _target_mask: u8,
        _dim_idx: i32,
    ) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn agg_chain_sort_cols_bad(&mut self, _agg: PlanId, _ch: PlanId) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn probe_spec_raises(&mut self, _keys_cs: PlanId) -> Result<bool, SiftError> {
        Ok(false)
    }
}

#[test]
fn quiet_custom_scan_walks_child_plans_for_raise_check() {
    let mut host = MockHost {
        nodes: BTreeMap::new(),
        lists: BTreeMap::new(),
    };
    host.add_custom_with_child(1, FPF_IS_QUIET_CUSTOM, 10, 2, 0);
    host.add_custom_with_child(4, FPF_IS_QUIET_CUSTOM, 11, 3, FPF_SELF_UNSAFE);
    host.nodes.insert(
        5,
        PlanNodeView {
            kind: FPK_CUSTOM_SCAN,
            list: PlanId(10),
            list_len: 1,
            ..Default::default()
        },
    );

    let mut w = FusePlanWalker::new(0, true, false);
    assert!(!w.plan_may_raise(&mut host, PlanId(1), 0).unwrap());
    assert!(w.plan_may_raise(&mut host, PlanId(4), 0).unwrap());
    assert!(w.plan_may_raise(&mut host, PlanId(5), 0).unwrap());
}
