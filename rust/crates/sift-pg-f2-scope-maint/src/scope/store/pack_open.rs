use crate::f2::scope::common::SIFT_SCOPEREF_ACTIVE;
use crate::shared::CPlanSnapshot;
pub use sift_abi::ffi::CSiftManifestScopeRef;

crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2_scope_ref(plan: Option<&CPlanSnapshot>, ord: i32) -> Option<CSiftManifestScopeRef> => { let plan = plan?; let scopes = { sift_pg_base::guard::opt_slice(plan.scopes, plan.nscopes.max(0) as usize) }; scopes.iter().find(|s| i32::from(s.scope_ord) == ord && s.flags & SIFT_SCOPEREF_ACTIVE != 0).copied() };
}
