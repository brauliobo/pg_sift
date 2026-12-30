pub(crate) use crate::crt::host::misc::{
    sift_r3_host_coll_ascii_lower_probe, sift_r3_host_coll_ctype_is_c,
    sift_r3_host_coll_is_utf8_det, sift_r3_host_get_default_btree_opclass,
    sift_r3_host_get_opclass_family, sift_r3_host_opclass_memo_begin,
    sift_r3_host_opclass_memo_slot, sift_r3_host_opclass_memo_valid, sift_r3_host_wait_event_new,
    sift_r3_host_wait_latch,
};
use crate::crt::host::{ERRCODE_OBJECT_NOT_IN_PREREQ, pg_err};
use crate::crt::{INVALID_OID, cstr_or_empty};
use core::cell::{Cell, RefCell};
use core::ffi::c_char;
use sift_host::SiftError;
/* ---- waits.c ---- */
const SIFT_WAIT_COUNT: usize = 7;
const WAIT_NAMES: [&[u8]; SIFT_WAIT_COUNT] = [
    b"SiftMaintenanceNap\0",
    b"SiftArenaWait\0",
    b"SiftParallelLeader\0",
    b"SiftLoadRing\0",
    b"SiftBuildGate\0",
    b"SiftMaintenancePace\0",
    b"SiftTailShrinkLock\0",
];
sift_pg_base::pg_backend_local! {
    static WAIT_IDS: RefCell<[u32; SIFT_WAIT_COUNT]> = const { RefCell::new([0; SIFT_WAIT_COUNT]) };
    static COLL_CACHE: Cell<(u32, bool)> = const { Cell::new((INVALID_OID, false)) };
    static OPCLASS_MEMO: RefCell<[(u32, u64, u32); 8]> = const { RefCell::new([(0, 0, 0); 8]) };
    static FOLLOW_REFRESHING: Cell<bool> = const { Cell::new(false) };
}
pub extern "C" fn sift_wait_event(w: u32) -> u32 {
    let idx = (w as usize).min(SIFT_WAIT_COUNT - 1);
    let cur = WAIT_IDS.with(|c| c.borrow()[idx]);
    if cur != 0 {
        return cur;
    }
    let id = unsafe { sift_r3_host_wait_event_new(WAIT_NAMES[idx].as_ptr().cast::<c_char>()) };
    WAIT_IDS.with(|c| c.borrow_mut()[idx] = id);
    id
}
pub(crate) unsafe fn sift_rs_r3_wait(w: u32, ms: i64) -> Result<(), SiftError> {
    let ev = sift_wait_event(w);
    unsafe { sift_r3_host_wait_latch(ev, ms) }
}
/* ---- collation.c ---- */
pub(crate) unsafe fn sift_rs_r3_collation_ascii_lower(collid: u32) -> Result<bool, SiftError> {
    unsafe {
        if collid == INVALID_OID {
            return Ok(false);
        }
        if sift_r3_host_coll_ctype_is_c(collid) {
            return Ok(true);
        }
        let (cached_id, cached_ok) = COLL_CACHE.with(Cell::get);
        if collid == cached_id {
            return Ok(cached_ok);
        }
        if !sift_r3_host_coll_is_utf8_det(collid) {
            COLL_CACHE.with(|c| c.set((collid, false)));
            return Ok(false);
        }
        let ok = sift_r3_host_coll_ascii_lower_probe(collid)?;
        COLL_CACHE.with(|c| c.set((collid, ok)));
        Ok(ok)
    }
}
/* ---- opclass.c ---- */
pub(crate) unsafe fn sift_rs_r3_default_btree_opclass(type_oid: u32) -> Result<u32, SiftError> {
    unsafe {
        let gen_id = sift_r3_host_opclass_memo_begin();
        let hit = OPCLASS_MEMO.with(|c| {
            c.borrow()
                .iter()
                .find_map(|&(t, g, oc)| (t == type_oid && g == gen_id).then_some(oc))
        });
        if let Some(oc) = hit {
            return Ok(oc);
        }
        let opclass = sift_r3_host_get_default_btree_opclass(type_oid)?;
        if sift_r3_host_opclass_memo_valid(gen_id) {
            let slot = sift_r3_host_opclass_memo_slot() & 7;
            OPCLASS_MEMO.with(|c| c.borrow_mut()[slot] = (type_oid, gen_id, opclass));
        }
        Ok(opclass)
    }
}
pub(crate) unsafe fn sift_rs_r3_default_btree_opfamily(type_oid: u32) -> Result<u32, SiftError> {
    unsafe {
        let opclass = sift_rs_r3_default_btree_opclass(type_oid)?;
        Ok(if opclass != INVALID_OID {
            sift_r3_host_get_opclass_family(opclass)
        } else {
            INVALID_OID
        })
    }
}
/* ---- follow.c flag ---- */
pub(crate) fn sift_rs_r3_follow_set_refreshing(val: bool) -> bool {
    FOLLOW_REFRESHING.with(|c| {
        let prev = c.get();
        c.set(val);
        prev
    })
}
pub(crate) fn sift_rs_r3_follow_is_refreshing() -> bool {
    FOLLOW_REFRESHING.with(Cell::get)
}
/* ---- build_guard.c ---- */
pub(crate) unsafe fn sift_rs_r3_build_guard_check(
    lib_build: *const c_char,
    other_build: *const c_char,
    max_len: usize,
) -> Result<(), SiftError> {
    unsafe {
        let lib = cstr_or_empty(lib_build);
        let other_raw = cstr_or_empty(other_build);
        let other = if max_len > 0 && other_raw.len() > max_len {
            &other_raw[..max_len]
        } else {
            other_raw
        };
        if lib == other {
            return Ok(());
        }
        let shown = if other.is_empty() { "(unknown)" } else { other };
        let msg = format!(
            "pg_sift build {lib} of this worker differs from build {shown} of the process that started it"
        );
        Err(pg_err(
            ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
            &msg,
            Some("The file of the pg_sift library was replaced while the server was running."),
            Some("Restart PostgreSQL after installing or upgrading pg_sift."),
        ))
    }
}
