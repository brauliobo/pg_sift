pub(crate) use crate::crt::host::misc::{
    sift_r3_host_coll_ascii_lower_probe, sift_r3_host_coll_ctype_is_c,
    sift_r3_host_coll_is_utf8_det, sift_r3_host_get_default_btree_opclass,
    sift_r3_host_get_opclass_family, sift_r3_host_opclass_memo_begin,
    sift_r3_host_opclass_memo_slot, sift_r3_host_opclass_memo_valid, sift_r3_host_wait_event_new,
    sift_r3_host_wait_latch,
};
use crate::crt::{INVALID_OID, cstr_or_empty, set_err};
use core::cell::{Cell, RefCell};
use core::ffi::c_char;
use sift_abi::{SiftErrBuf, SiftStatus};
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
thread_local! {
    static WAIT_IDS: RefCell<[u32; SIFT_WAIT_COUNT]> = const { RefCell::new([0; SIFT_WAIT_COUNT]) };
    static COLL_CACHE: Cell<(u32, bool)> = const { Cell::new((INVALID_OID, false)) };
    static OPCLASS_MEMO: RefCell<[(u32, u64, u32); 8]> = const { RefCell::new([(0, 0, 0); 8]) };
    static FOLLOW_REFRESHING: Cell<bool> = const { Cell::new(false) };
}
#[unsafe(no_mangle)]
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
pub(crate) unsafe extern "C" fn sift_rs_r3_wait(
    w: u32,
    ms: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ev = sift_wait_event(w);
    unsafe { sift_r3_host_wait_latch(ev, ms, err) }
}
/* ---- collation.c ---- */
pub(crate) unsafe extern "C" fn sift_rs_r3_collation_ascii_lower(
    collid: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if collid == INVALID_OID {
            *out_ok = false;
            return SiftStatus::Ok;
        }
        if sift_r3_host_coll_ctype_is_c(collid) {
            *out_ok = true;
            return SiftStatus::Ok;
        }
        let (cached_id, cached_ok) = COLL_CACHE.with(Cell::get);
        if collid == cached_id {
            *out_ok = cached_ok;
            return SiftStatus::Ok;
        }
        if !sift_r3_host_coll_is_utf8_det(collid) {
            COLL_CACHE.with(|c| c.set((collid, false)));
            *out_ok = false;
            return SiftStatus::Ok;
        }
        let mut ok = false;
        st_try!(sift_r3_host_coll_ascii_lower_probe(collid, &mut ok, err));
        COLL_CACHE.with(|c| c.set((collid, ok)));
        *out_ok = ok;
        SiftStatus::Ok
    }
}
/* ---- opclass.c ---- */
pub(crate) unsafe extern "C" fn sift_rs_r3_default_btree_opclass(
    type_oid: u32,
    out_opclass: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let gen_id = sift_r3_host_opclass_memo_begin();
        let hit = OPCLASS_MEMO.with(|c| {
            let m = c.borrow();
            for &(t, g, oc) in m.iter() {
                if t == type_oid && g == gen_id {
                    return Some(oc);
                }
            }
            None
        });
        if let Some(oc) = hit {
            *out_opclass = oc;
            return SiftStatus::Ok;
        }
        let mut opclass = INVALID_OID;
        st_try!(sift_r3_host_get_default_btree_opclass(
            type_oid,
            &mut opclass,
            err
        ));
        if sift_r3_host_opclass_memo_valid(gen_id) {
            let slot = sift_r3_host_opclass_memo_slot() & 7;
            OPCLASS_MEMO.with(|c| c.borrow_mut()[slot] = (type_oid, gen_id, opclass));
        }
        *out_opclass = opclass;
        SiftStatus::Ok
    }
}
pub(crate) unsafe extern "C" fn sift_rs_r3_default_btree_opfamily(
    type_oid: u32,
    out_opfamily: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut opclass = INVALID_OID;
        st_try!(sift_rs_r3_default_btree_opclass(
            type_oid,
            &mut opclass,
            err
        ));
        let fam = if opclass != INVALID_OID {
            sift_r3_host_get_opclass_family(opclass)
        } else {
            INVALID_OID
        };
        *out_opfamily = fam;
        SiftStatus::Ok
    }
}
/* ---- follow.c flag ---- */
pub(crate) extern "C" fn sift_rs_r3_follow_set_refreshing(val: bool) -> bool {
    FOLLOW_REFRESHING.with(|c| {
        let prev = c.get();
        c.set(val);
        prev
    })
}
pub(crate) extern "C" fn sift_rs_r3_follow_is_refreshing() -> bool {
    FOLLOW_REFRESHING.with(Cell::get)
}
/* ---- build_guard.c ---- */
pub(crate) unsafe extern "C" fn sift_rs_r3_build_guard_check(
    lib_build: *const c_char,
    other_build: *const c_char,
    max_len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let lib = cstr_or_empty(lib_build);
        let other_raw = cstr_or_empty(other_build);
        let other = if max_len > 0 && other_raw.len() > max_len {
            &other_raw[..max_len]
        } else {
            other_raw
        };
        if lib == other {
            return SiftStatus::Ok;
        }
        let shown = if other.is_empty() { "(unknown)" } else { other };
        let msg = format!(
            "pg_sift build {lib} of this worker differs from build {shown} of the process that started it"
        );
        set_err(
            err,
            SiftStatus::ErrInvalidParam,
            &msg,
            Some("The file of the pg_sift library was replaced while the server was running."),
            Some("Restart PostgreSQL after installing or upgrading pg_sift."),
        )
    }
}
