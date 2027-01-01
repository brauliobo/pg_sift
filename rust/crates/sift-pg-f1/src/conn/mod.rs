pub mod decl;
pub mod driver;
pub mod fill_found;
pub mod keys_probe;
pub mod pg;
use crate::abi::bm::{SiftConnStampC, sift_r3_mcxt_current};
pub use crate::abi::consts_shared::{SIFT_CONN_NO_JOURNAL, SIFT_CONN_OVERFLOW};
pub use crate::consts::SIFT_CONN_OK;
use crate::table::host_helpers::{host_alloc, host_free};
use crate::tomb::abi::CSiftTombLog;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::{HostRel, HostSnap};
use sift_col_api::ConnWhy;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use std::collections::BTreeMap;
pub const SIFT_CONN_STAMP_CLEAN: u32 = 2;
pub use sift_pg_col::host::types::{
    SIFT_PJ_TAG_WORDS, SIFT_TOMB_TAG_MAX, SiftConnGenC, SiftConnSpecC, SiftConnSpecsC, SiftConnTagsC,
};
pub const CONN_TAGS_MAX_KEYS: u32 = 2048;
pub const CONN_AGE_MAX: u32 = 1u32 << 30;
pub const SIFT_TOMB_KEYCHG: u8 = 4;
pub const SIFT_TOMB_KEYADD: u8 = 5;
pub const SIFT_TOMB_KEY_WITNESS: u16 = 0x0001;
pub const SIFT_TOMB_KEPT: u16 = 0x0002;
pub const SIFT_TOMB_TAG_SHIFT: u32 = 2;
pub use crate::col::scope::journal::SiftConnKeysC;
const _: () = assert!(size_of::<SiftConnGenC>() == 24);
const _: () = assert!(size_of::<SiftConnKeysC>() == 40);
const _: () = assert!(offset_of!(SiftConnKeysC, nkept) == 32);
const _: () = assert!(size_of::<SiftConnTagsC>() == 2104);
const _: () = assert!(offset_of!(SiftConnTagsC, page_tags) == 24);
const _: () = assert!(offset_of!(SiftConnTagsC, map) == 56);
const _: () = assert!(size_of::<SiftConnSpecC>() == 32);
const _: () = assert!(size_of::<SiftConnSpecsC>() == 72);
use crate::common::{xid_is_normal, xid_precedes};
use crate::conn::pg::walk::{
    ConnWalkHandle, read_conn_journal_info, sift_r3_conn_tags_fill_cb, sift_r3_conn_xid_aborted,
};
#[inline]
pub(crate) fn conn_key_tag(key: i64) -> u16 {
    (1 + (((key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64) >> 50) % u64::from(SIFT_TOMB_TAG_MAX))) as u16
}
#[inline]
fn journal_tag_set(page_tags: &mut [u64; SIFT_PJ_TAG_WORDS], tag: u16) {
    let bit = (tag as usize) & (SIFT_PJ_TAG_WORDS * 64 - 1);
    page_tags[bit / 64] |= 1u64 << (bit % 64);
}
#[derive(Default)]
pub(crate) struct ConnJournalInfo<'a> {
    pub(crate) why: c_int,
    pub(crate) lineage: u64,
    pub(crate) trim: u32,
    pub(crate) tagatt: i16,
    pub(crate) snap_xmin: u32,
    pub(crate) next_xid: u32,
    pub(crate) log: Option<PgRef<'a, CSiftTombLog>>,
}
pub(crate) unsafe fn conn_vouch_impl<'a>(
    heap: &HostRel,
    index: &'a HostRel,
    stamp: &SiftConnStampC,
    snap: Option<&HostSnap>,
) -> Result<ConnJournalInfo<'a>, SiftError> {
    let mut info = unsafe { read_conn_journal_info(heap, index, snap)? };
    if info.why == SIFT_CONN_OK {
        info.why = if info.lineage != stamp.lineage {
            ConnWhy::Lineage as i32
        } else if !xid_is_normal(stamp.xmin) || xid_precedes(stamp.xmin, info.next_xid.wrapping_sub(CONN_AGE_MAX)) {
            ConnWhy::Aged as i32
        } else if xid_is_normal(info.trim) && xid_precedes(stamp.xmin, info.trim) {
            ConnWhy::Trimmed as i32
        } else if xid_precedes(info.snap_xmin, stamp.xmin) {
            ConnWhy::Older as i32
        } else {
            SIFT_CONN_OK
        };
    }
    Ok(info)
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn conn_changed_impl(
    heap: &HostRel,
    index: &HostRel,
    stamp: &SiftConnStampC,
    snap: Option<&HostSnap>,
    cap: u32,
    adds: bool,
    mode: c_int,
    mut tags: Option<&mut SiftConnTagsC>,
    out: &mut SiftConnKeysC,
) -> Result<c_int, SiftError> {
    unsafe {
        *out = SiftConnKeysC::default();
        let ConnJournalInfo { why, log, tagatt, .. } = conn_vouch_impl(heap, index, stamp, snap)?;
        if why != SIFT_CONN_OK {
            return Ok(why);
        }
        use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
        let cx = PgMemCtx::small(McxtRef::from_raw(sift_r3_mcxt_current()), c"sift key journal walk")?;
        let mut walk = ConnWalkHandle::open(
            index,
            log.map(|p| &mut *p.as_ptr()),
            stamp.xmin,
            adds,
            tags.as_deref(),
            tagatt,
            cx.mcxt(),
        )?;
        let mut map: BTreeMap<i64, (bool, bool)> = BTreeMap::new();
        let mut nkept = 0u64;
        let mut last_xid = 0u32;
        let mut last_void = false;
        let mut overflow = false;
        while let Some(rec) = walk.next_entry()? {
            let witness = (rec.flags & SIFT_TOMB_KEY_WITNESS) != 0;
            let keeps = (rec.flags & SIFT_TOMB_KEPT) != 0;
            if (rec.kind as u8 != SIFT_TOMB_KEYCHG && !(adds && rec.kind as u8 == SIFT_TOMB_KEYADD))
                || xid_precedes(rec.xid, stamp.xmin)
                || (witness && mode != 1)
            {
                continue;
            }
            if let Some(tr) = tags.as_deref_mut() {
                let tag = (rec.flags >> SIFT_TOMB_TAG_SHIFT) & (SIFT_TOMB_TAG_MAX as u16);
                let wanted = if tag == 0 || tr.att != tagatt {
                    tr.saw_untagged = true;
                    true
                } else {
                    if tr.fill.is_some() {
                        sift_r3_conn_tags_fill_cb(tr)?;
                    }
                    tr.all || ((tr.map[(tag / 8) as usize] >> (tag % 8)) & 1) != 0
                };
                if !wanted {
                    continue;
                }
            }
            if mode == 2 && keeps {
                nkept += 1;
                continue;
            }
            if rec.xid != last_xid {
                last_xid = rec.xid;
                sift_r3_conn_xid_aborted(last_xid, &mut last_void);
            }
            if last_void {
                continue;
            }
            let key = rec.succ as i64;
            let is_add = rec.kind as u8 == SIFT_TOMB_KEYADD;
            let kept_flag = keeps || witness;
            if let Some(e) = map.get_mut(&key) {
                e.0 &= kept_flag;
                e.1 |= is_add;
            } else {
                if map.len() as u32 >= cap {
                    overflow = true;
                    break;
                }
                map.insert(key, (kept_flag, is_add));
            }
        }
        drop(walk);
        drop(cx);
        if overflow {
            return Ok(SIFT_CONN_OVERFLOW);
        }
        let nk = map.len();
        out.nkept = nkept;
        if nk != 0 {
            let cx = McxtRef::from_raw(sift_r3_mcxt_current());
            let keys = cx.alloc_zeroed_slice::<i64>(nk)?;
            let kept = cx.alloc_zeroed_slice::<bool>(nk)?;
            let added = cx.alloc_zeroed_slice::<bool>(nk)?;
            for (i, (key, (keep, add))) in map.into_iter().enumerate() {
                (keys[i], kept[i], added[i]) = (key, keep, add);
            }
            *out = SiftConnKeysC {
                keys: keys.as_mut_ptr(),
                kept: kept.as_mut_ptr(),
                added: added.as_mut_ptr(),
                n: nk as u32,
                cap: nk as u32,
                nkept,
            };
        }
        Ok(SIFT_CONN_OK)
    }
}
/* ---------- FFI entrypoints ---------- */
pub fn sift_conn_why_name(why: c_int) -> &'static core::ffi::CStr {
    const CONNECTION_REASON_NAMES: [&core::ffi::CStr; 9] = [
        c"ok",
        c"no journal",
        c"log not complete",
        c"other lineage",
        c"trimmed",
        c"snapshot",
        c"snapshot older than the stamp",
        c"stamp aged",
        c"too many changed keys",
    ];
    CONNECTION_REASON_NAMES.get(why as usize).copied().unwrap_or(c"ok")
}
pub unsafe fn sift_conn_has(k: &SiftConnKeysC, key: i64) -> bool {
    unsafe { crate::guard::opt_slice(k.keys, k.n as usize) }.binary_search(&key).is_ok()
}
pub unsafe fn sift_conn_keys_free(k: &mut SiftConnKeysC) {
    let keys = core::mem::take(k);
    unsafe {
        host_free(keys.keys);
        host_free(keys.kept);
        host_free(keys.added)
    }
}
pub fn sift_conn_tags_add(tr: &mut SiftConnTagsC, keys: &[i64]) {
    tr.n = tr.n.saturating_add(keys.len() as u32);
    tr.all |= tr.n > CONN_TAGS_MAX_KEYS;
    if tr.all {
        return;
    }
    for &key in keys {
        let tag = conn_key_tag(key);
        tr.map[(tag / 8) as usize] |= 1u8 << (tag % 8);
        journal_tag_set(&mut tr.page_tags, tag);
    }
}
pub unsafe extern "C" fn sift_conn_tags_lazy(
    att: i16,
    fill: Option<unsafe extern "C" fn(*mut SiftConnTagsC, *mut c_void)>,
    arg: *mut c_void,
) -> *mut SiftConnTagsC {
    unsafe {
        let cur = sift_r3_mcxt_current();
        let t: *mut SiftConnTagsC = host_alloc(cur, size_of::<SiftConnTagsC>(), 8, true).cast();
        (*t).att = att;
        (*t).fill = fill;
        (*t).arg = arg;
        t
    }
}
pub unsafe fn sift_rs_conn_take(
    heap: &HostRel,
    index: &HostRel,
    resolve: Option<&HostSnap>,
    stamp: &mut SiftConnStampC,
) -> Result<c_int, SiftError> {
    let info = unsafe { read_conn_journal_info(heap, index, resolve)? };
    if info.why != SIFT_CONN_OK {
        return Ok(info.why);
    }
    if xid_is_normal(info.trim) && xid_precedes(info.snap_xmin, info.trim) {
        return Ok(ConnWhy::Trimmed as i32);
    }
    *stamp = SiftConnStampC { lineage: info.lineage, xmin: info.snap_xmin, reserved: 0 };
    Ok(SIFT_CONN_OK)
}
pub use pg::walk::connection_generation as sift_rs_conn_gen;
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_conn: sift_pg_base::FnTable<33> = sift_pg_base::FnTable([
    decl::sift_conn_integer_type as *const (),
    decl::sift_conn_specs_free as *const (),
    pg::cpg::sift_conn_connect as *const (),
    pg::cpg::sift_conn_relation_oid as *const (),
    pg::cpg::sift_conn_text as *const (),
    pg::io::sift_conn_added_row as *const (),
    pg::io::sift_conn_build_children as *const (),
    pg::io::sift_conn_children as *const (),
    pg::io::sift_conn_depend as *const (),
    pg::io::sift_conn_ended_row as *const (),
    pg::io::sift_conn_index_column as *const (),
    pg::io::sift_conn_is_consumer_edge as *const (),
    pg::io::sift_conn_journal_on as *const (),
    pg::io::sift_conn_journal_tagatt as *const (),
    pg::io::sift_conn_parent_key as *const (),
    pg::io::sift_conn_record as *const (),
    pg::io::sift_conn_specs as *const (),
    pg::walk::sift_conn_auto as *const (),
    pg::walk::sift_conn_changed_by as *const (),
    pg::walk::sift_conn_enable as *const (),
    pg::walk::sift_conn_horizon as *const (),
    pg::walk::sift_conn_leaves as *const (),
    pg::walk::sift_conn_resolve as *const (),
    pg::walk::sift_conn_tags as *const (),
    pg::walk::sift_conn_take as *const (),
    pg::walk::sift_conn_vouches as *const (),
    pg::fill::sift_conn_probe_begin_on as *const (),
    pg::fill::sift_conn_probe_close as *const (),
    pg::fill::sift_conn_probe_key as *const (),
    pg::fill::sift_conn_probe_open as *const (),
    pg::fill::sift_conn_probe_reads as *const (),
    pg::fill::sift_conn_rows_of as *const (),
    pg::fill::sift_conn_slot_word as *const (),
]);
