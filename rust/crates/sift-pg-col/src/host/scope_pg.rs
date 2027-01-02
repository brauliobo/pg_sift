#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::handles::{SiftConnTags, SiftKeyMap, SiftMetaPageData, SiftScopeSpec};
#[cfg(feature = "host-pg")]
use sift_abi::{HostRel, HostSnap, PgList, SiftErrBuf, SiftStatus};

#[repr(C)]
#[derive(Debug, Default)]
pub struct ScopeColumn {
    pub refusal: *const core::ffi::c_char,
    pub label: *const core::ffi::c_char,
    pub typid: u32,
    pub is_virtual: bool,
    pub selectable: bool,
    pub rls: bool,
    pub temporary: bool,
    pub partition: bool,
    pub row_security: bool,
}

#[cfg(feature = "host-pg")]
pub use crate::scope::declaration::SpecView;
#[cfg(feature = "host-pg")]
pub use crate::scope::journal::{SiftConnKeysC, SiftConnStampC};

host_group! { scope_pg: ScopePgHost {
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    raw sift_sc_wait_lock(eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_spec_view(spec: *const SiftScopeSpec, hop: i32, out: *mut SpecView);
    #[cfg(feature = "host-pg")]
    raw sift_sc_pair(index: *mut HostRel, member: i16, key: i16, unique: *mut bool) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_sc_count_btree();
    #[cfg(feature = "host-pg")]
    raw sift_sc_memo_valid(ring: i32, generation: u64) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_sc_register_groups();
    #[cfg(feature = "host-pg")]
    raw sift_sc_spec(index: *mut HostRel, ord: i32, count: *mut i32, spec: *mut *mut SiftScopeSpec, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_has_specs(index: *mut HostRel, present: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_column(rel: *mut HostRel, att: i16, out: *mut ScopeColumn, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_memo_hashes(index: u32, btree: u32, ihash: *mut u32, bhash: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_predicate(index: u32, pred: *mut *mut PgList, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_predicate_text(index: u32, rel: *mut HostRel, text: *mut *mut c_char, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_predicate_attrs(index: u32, attrs: *mut i16, count: *mut i32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_needs(needs: *mut PgList, rel: *mut HostRel, member: i16, key: i16, out: *mut *mut PgList, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_ensure(needs: *mut PgList, index: *mut HostRel, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_set_option(index: *mut HostRel, text: *const c_char, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_parent(rel: *mut HostRel, edge: *mut HostRel, out: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_index_ref(index: *mut HostRel, out: *mut *const c_char, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_am(am: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_memo_begin(ring: i32, generation: *mut u64, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_vouches(rel: *mut HostRel, heap: *mut HostRel, index: *mut HostRel, stamp: *const SiftConnStampC, snap: *mut HostSnap, why: *mut i32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_changed_by(rel: *mut HostRel, heap: *mut HostRel, index: *mut HostRel, stamp: *const SiftConnStampC, snap: *mut HostSnap, cap: u32, tags: *mut SiftConnTags, keys: *mut SiftConnKeysC, why: *mut i32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_group_members(heap: *mut HostRel, snap: *mut HostSnap, groups: *const SiftConnKeysC, btree: u32, cap: u32, key: i16, member: i16, members: *mut *mut i64, count: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_groups(index: *mut HostRel, ord: i32, km: *mut SiftKeyMap, snap: *mut HostSnap, keys: *const i64, nkeys: u32, result: *mut *mut i64, count: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_lazy_tags(att: i16, arg: *mut c_void, tags: *mut *mut SiftConnTags, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_enable(heap: *mut HostRel, index: *mut HostRel, read_after: bool, att: i16, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_snapshot(snap: *mut *mut HostSnap, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_paid(index: *mut HostRel, meta: *mut SiftMetaPageData, ord: i32, paid: *mut u64, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_kept(index: *mut HostRel, ord: i32, kept: *mut i32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_rows(rel: *mut HostRel, rows: *mut f64, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_owner_specs(owner: u32, index: *mut HostRel, fact: *mut u32, count: *mut i32, out: *mut *mut *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_comment(index: u32, out: *mut *mut c_char, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_owner(relid: u32, owner: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_journal_name(rel: *mut HostRel, member: *const c_char, key: *const c_char, name: *mut *mut c_char, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_create_journal(rel: *mut HostRel, m: *const c_char, k: *const c_char, sql: *const c_char, name: *mut c_char, empty: bool, out: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_managed_journals(journals: *mut *mut u32, count: *mut i32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_journal_used(index: u32, used: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_validate_group(heap: u32, xmin: *mut u32, journals: *const u32, count: i32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_validate_finish(xmin: u32, journals: *const u32, count: i32, eb: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_sc_implied(index: *mut HostRel, pred: *mut PgList, implied: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
} }
