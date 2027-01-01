use super::pg_leaf::sift_pg_plan_scopes as sift_f2b_hook_plan_scopes;
use crate::f2::scope::common::SIFT_SCOPEREF_ACTIVE;

use core::ptr;

pub use sift_abi::ffi::CSiftManifestScopeRef;
pub(crate) unsafe fn sift_f2_scope_ref(plan: *const sift_pg_sys::pg::Plan, ord: i32) -> *const CSiftManifestScopeRef {
    unsafe {
        if plan.is_null() {
            return ptr::null();
        }
        let (mut scopes_ptr, mut nscopes) = (ptr::null(), 0i32);
        sift_f2b_hook_plan_scopes(plan, &mut scopes_ptr, &mut nscopes);
        if scopes_ptr.is_null() || nscopes <= 0 {
            return ptr::null();
        }
        let scopes = sift_pg_base::guard::opt_slice(scopes_ptr, nscopes.max(0) as usize);
        for (i, s) in scopes.iter().enumerate() {
            if i32::from(s.scope_ord) == ord && (s.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                return scopes_ptr.add(i);
            }
        }
        ptr::null()
    }
}
