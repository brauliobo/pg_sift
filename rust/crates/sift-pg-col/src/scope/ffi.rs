use super::declaration::SpecView;
use core::ffi::{c_char, c_void};
use sift_abi::handles::{SiftConnTags, SiftKeyMap, SiftMetaPageData, SiftScopeSpec};
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
#[repr(C)]
#[derive(Default)]
pub(super) struct ScopeColumn {
    pub refusal: *const c_char,
    pub label: *const c_char,
    pub typid: u32,
    pub is_virtual: bool,
    pub selectable: bool,
    pub rls: bool,
    pub temporary: bool,
    pub partition: bool,
    pub row_security: bool,
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(super) fn sift_sc_wait_lock(eb: *mut SiftErrBuf) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_sc_spec_view(spec: *const SiftScopeSpec, hop: i32, out: *mut SpecView);
    pub(super) fn sift_sc_pair(index: *mut HostRel, member: i16, key: i16, unique: *mut bool) -> bool;
    pub(super) fn sift_sc_count_btree();
    pub(super) fn sift_sc_memo_valid(ring: i32, generation: u64) -> bool;
    #[link_name = "UnregisterSnapshot"]
    pub(super) fn sift_sc_release_snapshot(snap: *mut HostSnap);
    pub(super) fn sift_sc_floor(meta: *mut SiftMetaPageData, ord: i32, out: *mut sift_abi::ffi::CSiftConnStamp);
    pub(super) fn sift_sc_register_groups();
}
sift_pg_base::pg_status! {
    pub(super) fn sift_sc_spec(index: *mut HostRel, ord: i32, count: *mut i32, spec: *mut *mut SiftScopeSpec);
    pub(super) fn sift_sc_has_specs(index: *mut HostRel, present: *mut bool);
    pub(super) fn sift_sc_column(rel: *mut HostRel, att: i16, out: *mut ScopeColumn);
    pub(super) fn sift_sc_memo_hashes(index: u32, btree: u32, ihash: *mut u32, bhash: *mut u32);
    pub(super) fn sift_sc_predicate(index: u32, pred: *mut *mut sift_abi::PgList);
    pub(super) fn sift_sc_predicate_text(index: u32, rel: *mut HostRel, text: *mut *mut c_char);
    pub(super) fn sift_sc_predicate_attrs(index: u32, attrs: *mut i16, count: *mut i32);
    pub(super) fn sift_sc_needs(needs: *mut sift_abi::PgList, rel: *mut HostRel, member: i16, key: i16, out: *mut *mut sift_abi::PgList);
    pub(super) fn sift_sc_ensure(needs: *mut sift_abi::PgList, index: *mut HostRel);
    pub(super) fn sift_sc_set_option(index: *mut HostRel, text: *const c_char);
    pub(super) fn sift_sc_parent(rel: *mut HostRel, edge: *mut HostRel, out: *mut u32);
    pub(super) fn sift_sc_index_ref(index: *mut HostRel, out: *mut *const c_char);
    pub(super) fn sift_sc_names(cols: *mut sift_abi::PgList, names: *mut *mut *const c_char, n: *mut i32);
    pub(super) fn sift_sc_am(am: *mut u32);
    pub(super) fn sift_sc_memo_begin(ring: i32, generation: *mut u64);
    pub(super) fn sift_sc_take(heap: *mut HostRel, index: *mut HostRel, snap: *mut HostSnap, stamp: *mut super::journal::SiftConnStampC, why: *mut i32);
    pub(super) fn sift_sc_vouches(rel: *mut HostRel, heap: *mut HostRel, index: *mut HostRel, stamp: *const super::journal::SiftConnStampC, snap: *mut HostSnap, why: *mut i32);
    pub(super) fn sift_sc_changed_by(rel: *mut HostRel, heap: *mut HostRel, index: *mut HostRel, stamp: *const super::journal::SiftConnStampC, snap: *mut HostSnap, cap: u32, tags: *mut SiftConnTags, keys: *mut super::journal::SiftConnKeysC, why: *mut i32);
    pub(super) fn sift_sc_group_members(heap: *mut HostRel, snap: *mut HostSnap, groups: *const super::journal::SiftConnKeysC, btree: u32, cap: u32, key: i16, member: i16, members: *mut *mut i64, count: *mut u32);
    pub(super) fn sift_sc_groups(index: *mut HostRel, ord: i32, km: *mut SiftKeyMap, snap: *mut HostSnap, keys: *const i64, nkeys: u32, result: *mut *mut i64, count: *mut u32);
    pub(super) fn sift_sc_tags(att: i16, keys: *mut i64, count: u32, km: *mut SiftKeyMap, tags: *mut *mut SiftConnTags);
    pub(super) fn sift_sc_lazy_tags(att: i16, arg: *mut c_void, tags: *mut *mut SiftConnTags);
    pub(super) fn sift_sc_enable(heap: *mut HostRel, index: *mut HostRel, read_after: bool, att: i16);
    pub(super) fn sift_sc_snapshot(snap: *mut *mut HostSnap);
    pub(super) fn sift_sc_paid(index: *mut HostRel, meta: *mut SiftMetaPageData, ord: i32, paid: *mut u64);
    pub(super) fn sift_sc_kept(index: *mut HostRel, ord: i32, kept: *mut i32);
    pub(super) fn sift_sc_rows(rel: *mut HostRel, rows: *mut f64);
    pub(super) fn sift_sc_owner_specs(owner: u32, index: *mut HostRel, fact: *mut u32, count: *mut i32, out: *mut *mut *mut c_void);
    pub(super) fn sift_sc_comment(index: u32, out: *mut *mut c_char);
    pub(super) fn sift_sc_owner(relid: u32, owner: *mut bool);
    pub(super) fn sift_sc_journal_name(rel: *mut HostRel, member: *const c_char, key: *const c_char, name: *mut *mut c_char);
    pub(super) fn sift_sc_create_journal(rel: *mut HostRel, m: *const c_char, k: *const c_char, sql: *const c_char, name: *mut c_char, empty: bool, out: *mut u32);
    pub(super) fn sift_sc_managed_journals(journals: *mut *mut u32, count: *mut i32);
    pub(super) fn sift_sc_journal_used(index: u32, used: *mut bool);
    pub(super) fn sift_sc_validate_group(heap: u32, xmin: *mut u32, journals: *const u32, count: i32);
    pub(super) fn sift_sc_validate_finish(xmin: u32, journals: *const u32, count: i32);
    pub(super) fn sift_sc_implied(index: *mut HostRel, pred: *mut sift_abi::PgList, implied: *mut bool);
    pub(super) fn sift_sc_tagatt(index: *mut HostRel, att: *mut i16);
}
#[inline]
pub(super) unsafe fn sift_sc_index_heap(
    index: u32,
    missing_ok: bool,
    heap: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::pg_prim::pg_try_eb(eb, || {
            *heap = sift_pg_base::pg::externs::IndexGetRelation(index, missing_ok);
        })
    }
}
