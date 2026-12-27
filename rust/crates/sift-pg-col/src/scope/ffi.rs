use super::declaration::SpecView;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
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
    pub(super) fn sift_sc_spec_view(spec: *const c_void, hop: i32, out: *mut SpecView);
    pub(super) fn sift_sc_spec(
        index: *mut sift_abi::HostRel,
        ord: i32,
        count: *mut i32,
        spec: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_has_specs(
        index: *mut sift_abi::HostRel,
        present: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_column(
        rel: *mut sift_abi::HostRel,
        att: i16,
        out: *mut ScopeColumn,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_memo_hashes(
        index: u32,
        btree: u32,
        ihash: *mut u32,
        bhash: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_predicate(
        index: u32,
        pred: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_predicate_text(
        index: u32,
        rel: *mut sift_abi::HostRel,
        text: *mut *mut c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_predicate_attrs(
        index: u32,
        attrs: *mut i16,
        count: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_needs(
        needs: *mut c_void,
        rel: *mut sift_abi::HostRel,
        member: i16,
        key: i16,
        out: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_ensure(
        needs: *mut c_void,
        index: *mut sift_abi::HostRel,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_set_option(
        index: *mut sift_abi::HostRel,
        text: *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_pair(
        index: *mut sift_abi::HostRel,
        member: i16,
        key: i16,
        unique: *mut bool,
    ) -> bool;
    pub(super) fn sift_sc_parent(
        rel: *mut sift_abi::HostRel,
        edge: *mut sift_abi::HostRel,
        out: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_index_ref(
        index: *mut sift_abi::HostRel,
        out: *mut *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_count_btree();
    pub(super) fn sift_sc_index_heap(
        index: u32,
        missing_ok: bool,
        heap: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_names(
        cols: *mut c_void,
        names: *mut *mut *const c_char,
        n: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_am(am: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_sc_memo_begin(
        ring: i32,
        generation: *mut u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_memo_valid(ring: i32, generation: u64) -> bool;
    pub(super) fn sift_sc_take(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        snap: *mut c_void,
        stamp: *mut super::journal::SiftConnStampC,
        why: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_vouches(
        rel: *mut sift_abi::HostRel,
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        stamp: *const super::journal::SiftConnStampC,
        snap: *mut c_void,
        why: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_changed_by(
        rel: *mut sift_abi::HostRel,
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        stamp: *const super::journal::SiftConnStampC,
        snap: *mut c_void,
        cap: u32,
        tags: *mut c_void,
        keys: *mut super::journal::SiftConnKeysC,
        why: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_group_members(
        heap: *mut sift_abi::HostRel,
        snap: *mut c_void,
        groups: *const super::journal::SiftConnKeysC,
        btree: u32,
        cap: u32,
        key: i16,
        member: i16,
        members: *mut *mut i64,
        count: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_groups(
        index: *mut sift_abi::HostRel,
        ord: i32,
        km: *mut c_void,
        snap: *mut c_void,
        keys: *const i64,
        nkeys: u32,
        result: *mut *mut i64,
        count: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_tags(
        att: i16,
        keys: *mut c_void,
        count: u32,
        km: *mut c_void,
        tags: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_lazy_tags(
        att: i16,
        arg: *mut c_void,
        tags: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_enable(
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        read_after: bool,
        att: i16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_snapshot(snap: *mut *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_sc_release_snapshot(snap: *mut c_void);
    pub(super) fn sift_sc_floor(meta: *mut c_void, ord: i32, out: *mut c_void);
    pub(super) fn sift_sc_paid(
        index: *mut sift_abi::HostRel,
        meta: *mut c_void,
        ord: i32,
        paid: *mut u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_kept(
        index: *mut sift_abi::HostRel,
        ord: i32,
        kept: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_register_groups();
    pub(super) fn sift_sc_rows(
        rel: *mut sift_abi::HostRel,
        rows: *mut f64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_owner_specs(
        owner: u32,
        index: *mut sift_abi::HostRel,
        fact: *mut u32,
        count: *mut i32,
        out: *mut *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_comment(
        index: u32,
        out: *mut *mut c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_owner(relid: u32, owner: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_sc_journal_name(
        rel: *mut sift_abi::HostRel,
        member: *const c_char,
        key: *const c_char,
        name: *mut *mut c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_create_journal(
        rel: *mut sift_abi::HostRel,
        m: *const c_char,
        k: *const c_char,
        sql: *const c_char,
        name: *mut c_char,
        empty: bool,
        out: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_managed_journals(
        journals: *mut *mut u32,
        count: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_journal_used(
        index: u32,
        used: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_validate_group(
        heap: u32,
        xmin: *mut u32,
        journals: *const u32,
        count: i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_validate_finish(
        xmin: u32,
        journals: *const u32,
        count: i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_implied(
        index: *mut sift_abi::HostRel,
        pred: *mut c_void,
        implied: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_sc_tagatt(
        index: *mut sift_abi::HostRel,
        att: *mut i16,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub(super) fn sift_sc_wait_lock(eb: *mut SiftErrBuf) -> SiftStatus;
}
