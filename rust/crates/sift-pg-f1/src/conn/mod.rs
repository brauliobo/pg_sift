pub mod decl;
pub mod driver;
pub mod fill_found;
pub mod keys_probe;
pub mod pg;
use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SiftConnStampC, sift_r3_mcxt_current};
pub use crate::abi::consts_shared::{SIFT_CONN_NO_JOURNAL, SIFT_CONN_OVERFLOW};
pub use crate::consts::SIFT_CONN_OK;
use crate::table::host_helpers::{host_alloc, host_free};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf};
use sift_col_api::ConnWhy;
use sift_host::SiftError;
use sift_pg_base::host_result;
use std::collections::HashMap;
pub const SIFT_CONN_STAMP_CLEAN: u32 = 2;
pub use sift_pg_col::host::types::{
    SIFT_PJ_TAG_WORDS, SIFT_TOMB_TAG_MAX, SiftConnGenC, SiftConnSpecC, SiftConnSpecsC,
    SiftConnTagsC,
};
pub const CONN_TAGS_MAX_KEYS: u32 = 2048;
pub const CONN_AGE_MAX: u32 = 1u32 << 30;
pub const SIFT_TOMB_KEYCHG: u8 = 4;
pub const SIFT_TOMB_KEYADD: u8 = 5;
pub const SIFT_TOMB_KEY_WITNESS: u16 = 0x0001;
pub const SIFT_TOMB_KEPT: u16 = 0x0002;
pub const SIFT_TOMB_TAG_SHIFT: u32 = 2;
pub use crate::col::scope::journal::SiftConnKeysC;
#[derive(Copy, Clone, Debug, Default)]
pub struct ConnTombRecC {
    pub succ: u64,
    pub xid: u32,
    pub flags: u16,
    pub kind: u8,
    pub _pad: u8,
}
const _: () = assert!(size_of::<SiftConnGenC>() == 24);
const _: () = assert!(size_of::<SiftConnKeysC>() == 40);
const _: () = assert!(offset_of!(SiftConnKeysC, nkept) == 32);
const _: () = assert!(size_of::<SiftConnTagsC>() == 2104);
const _: () = assert!(offset_of!(SiftConnTagsC, page_tags) == 24);
const _: () = assert!(offset_of!(SiftConnTagsC, map) == 56);
const _: () = assert!(size_of::<SiftConnSpecC>() == 32);
const _: () = assert!(size_of::<SiftConnSpecsC>() == 72);
pub(crate) use crate::conn::pg::walk::{
    SiftR3ConnJournalInfoArgs, sift_r3_conn_gen_of, sift_r3_conn_journal_info,
    sift_r3_conn_keymap_hashes, sift_r3_conn_tags_fill_cb, sift_r3_conn_walk_begin,
    sift_r3_conn_walk_end, sift_r3_conn_walk_next, sift_r3_conn_xid_aborted,
};
#[inline]
fn xid_is_normal(x: u32) -> bool {
    x >= 3
}
#[inline]
fn xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}
#[inline]
pub(crate) fn conn_key_tag(key: i64) -> u16 {
    (1 + (((key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64) >> 50)
        % u64::from(SIFT_TOMB_TAG_MAX))) as u16
}
#[inline]
fn journal_tag_set(page_tags: &mut [u64; SIFT_PJ_TAG_WORDS], tag: u16) {
    let bit = (tag as usize) & (SIFT_PJ_TAG_WORDS * 64 - 1);
    page_tags[bit / 64] |= 1u64 << (bit % 64);
}
struct ConnJournalInfo {
    why: c_int,
    lineage: u64,
    trim: u32,
    tagatt: i16,
    snap_xmin: u32,
    next_xid: u32,
    log: *mut c_void,
}
unsafe fn read_conn_journal_info(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
) -> Result<ConnJournalInfo, SiftError> {
    let mut info = ConnJournalInfo {
        why: 0,
        lineage: 0,
        trim: 0,
        tagatt: 0,
        snap_xmin: 0,
        next_xid: 0,
        log: ptr::null_mut(),
    };
    unsafe {
        sift_r3_conn_journal_info(SiftR3ConnJournalInfoArgs {
            heap,
            index,
            snap,
            why_out: &mut info.why,
            lineage_out: &mut info.lineage,
            trim_out: &mut info.trim,
            tagatt_out: &mut info.tagatt,
            snap_xmin_out: &mut info.snap_xmin,
            next_xid_out: &mut info.next_xid,
            log_out: &mut info.log,
        })
    }?;
    Ok(info)
}
pub(crate) unsafe fn conn_vouch_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: &SiftConnStampC,
    snap: *mut HostSnap,
) -> Result<(c_int, *mut c_void, i16), SiftError> {
    let ConnJournalInfo {
        why,
        lineage,
        trim,
        tagatt,
        snap_xmin,
        next_xid,
        log,
    } = unsafe { read_conn_journal_info(heap, index, snap)? };
    if why != SIFT_CONN_OK {
        return Ok((why, ptr::null_mut(), 0));
    }
    if lineage != stamp.lineage {
        return Ok((ConnWhy::Lineage as i32, ptr::null_mut(), 0));
    }
    if !xid_is_normal(stamp.xmin) || xid_precedes(stamp.xmin, next_xid.wrapping_sub(CONN_AGE_MAX)) {
        return Ok((ConnWhy::Aged as i32, ptr::null_mut(), 0));
    }
    if xid_is_normal(trim) && xid_precedes(stamp.xmin, trim) {
        return Ok((ConnWhy::Trimmed as i32, ptr::null_mut(), 0));
    }
    if xid_precedes(snap_xmin, stamp.xmin) {
        return Ok((ConnWhy::Older as i32, ptr::null_mut(), 0));
    }
    Ok((SIFT_CONN_OK, log, tagatt))
}
pub(crate) struct ConnChangedImplArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) stamp: &'a0 SiftConnStampC,
    pub(crate) snap: *mut HostSnap,
    pub(crate) cap: u32,
    pub(crate) adds: bool,
    pub(crate) mode: c_int,
    pub(crate) tags: *mut SiftConnTagsC,
    pub(crate) out: *mut SiftConnKeysC,
}
pub(crate) unsafe fn conn_changed_impl(
    ConnChangedImplArgs {
        heap,
        index,
        stamp,
        snap,
        cap,
        adds,
        mode,
        tags,
        out,
    }: ConnChangedImplArgs<'_>,
) -> Result<c_int, SiftError> {
    unsafe {
        *out = SiftConnKeysC::default();
        let (why, log, tagatt) = conn_vouch_impl(heap, index, stamp, snap)?;
        if why != SIFT_CONN_OK {
            return Ok(why);
        }
        let mut walk = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        sift_r3_conn_walk_begin(index, log, stamp.xmin, adds, tags, tagatt, &mut walk)?;
        let mut map: HashMap<i64, (bool, bool)> = HashMap::with_capacity(64);
        let mut nkept = 0u64;
        let mut last_xid = 0u32;
        let mut last_void = false;
        let mut overflow = false;
        let walk_res = (|| -> Result<(), SiftError> {
            loop {
                let mut rec = ConnTombRecC::default();
                let mut has = false;
                sift_r3_conn_walk_next(walk, &mut rec, &mut has)?;
                if !has {
                    break;
                }
                let witness = (rec.flags & SIFT_TOMB_KEY_WITNESS) != 0;
                let keeps = (rec.flags & SIFT_TOMB_KEPT) != 0;
                if (rec.kind != SIFT_TOMB_KEYCHG && !(adds && rec.kind == SIFT_TOMB_KEYADD))
                    || xid_precedes(rec.xid, stamp.xmin)
                    || (witness && mode != 1)
                {
                    continue;
                }
                if !tags.is_null() {
                    let tr = &mut *tags;
                    let tag = (rec.flags >> SIFT_TOMB_TAG_SHIFT) & (SIFT_TOMB_TAG_MAX as u16);
                    let wanted = if tag == 0 || tr.att != tagatt {
                        tr.saw_untagged = true;
                        true
                    } else {
                        if tr.fill.is_some() {
                            host_result!(sift_r3_conn_tags_fill_cb(tags, index.cast()))?;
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
                let is_add = rec.kind == SIFT_TOMB_KEYADD;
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
            Ok(())
        })();
        let _ = sift_r3_conn_walk_end(walk, &mut eb);
        walk_res?;
        if overflow {
            return Ok(SIFT_CONN_OVERFLOW);
        }
        let nk = map.len();
        if nk > 0 {
            let mut items: Vec<(i64, bool, bool)> =
                map.into_iter().map(|(k, (kp, ad))| (k, kp, ad)).collect();
            sift_host::sort::sort_unstable_by_key(&mut items[..], |&(k, _, _)| k);
            let cur = sift_r3_mcxt_current();
            let kbuf: *mut i64 = host_alloc(cur, nk * size_of::<i64>(), 8, false).cast();
            let kpbuf: *mut bool = host_alloc(cur, nk * size_of::<bool>(), 1, false).cast();
            let adbuf: *mut bool = host_alloc(cur, nk * size_of::<bool>(), 1, false).cast();
            for (i, &(k, kp, ad)) in items.iter().enumerate() {
                *kbuf.add(i) = k;
                *kpbuf.add(i) = kp;
                *adbuf.add(i) = ad;
            }
            *out = SiftConnKeysC {
                keys: kbuf,
                kept: kpbuf,
                added: adbuf,
                n: nk as u32,
                cap: nk as u32,
                nkept,
            };
        } else {
            (*out).nkept = nkept;
        }
        let _ = SIFT_SEG_IMMUTABLE;
        Ok(SIFT_CONN_OK)
    }
}
/* ---------- FFI entrypoints ---------- */
pub fn sift_conn_why_name(why: c_int) -> *const c_char {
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
    CONNECTION_REASON_NAMES
        .get(why as usize)
        .copied()
        .unwrap_or(c"ok")
        .as_ptr()
}
pub unsafe fn sift_conn_has(k: *const SiftConnKeysC, key: i64) -> bool {
    let kr = unsafe { &*k };
    if kr.n == 0 || kr.keys.is_null() {
        return false;
    }
    let sl = unsafe { core::slice::from_raw_parts(kr.keys, kr.n as usize) };
    sl.binary_search(&key).is_ok()
}
pub unsafe extern "C" fn sift_conn_keys_free(k: *mut SiftConnKeysC) {
    let kr = unsafe { &mut *k };
    unsafe {
        if !kr.keys.is_null() {
            host_free(kr.keys);
        }
        if !kr.kept.is_null() {
            host_free(kr.kept);
        }
        if !kr.added.is_null() {
            host_free(kr.added);
        }
    }
    *kr = SiftConnKeysC::default();
}
pub unsafe fn sift_conn_tags_add(t: *mut SiftConnTagsC, keys: *const i64, nkeys: u32) {
    let tr = unsafe { &mut *t };
    tr.all |= tr.n.saturating_add(nkeys) > CONN_TAGS_MAX_KEYS;
    tr.n = tr.n.saturating_add(nkeys);
    if tr.all {
        return;
    }
    for i in 0..(nkeys as usize) {
        let tag = conn_key_tag(unsafe { *keys.add(i) });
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
pub unsafe fn sift_rs_conn_tags(
    att: i16,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    out: *mut *mut SiftConnTagsC,
) -> Result<(), SiftError> {
    unsafe {
        if nkeys > CONN_TAGS_MAX_KEYS {
            *out = ptr::null_mut();
            return Ok(());
        }
        let t = sift_conn_tags_lazy(att, None, ptr::null_mut());
        if km.is_null() {
            sift_conn_tags_add(t, keys, nkeys);
        } else if nkeys > 0 {
            let mut words = vec![0i64; nkeys as usize];
            sift_r3_conn_keymap_hashes(km, keys, nkeys, words.as_mut_ptr());
            sift_conn_tags_add(t, words.as_ptr(), nkeys);
        }
        *out = t;
        Ok(())
    }
}
pub unsafe fn sift_rs_conn_take(
    heap: *mut HostRel,
    index: *mut HostRel,
    resolve: *mut HostSnap,
    stamp: *mut SiftConnStampC,
    gen_out: *mut SiftConnGenC,
    out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let ConnJournalInfo {
            why,
            lineage,
            trim,
            tagatt: _,
            snap_xmin,
            next_xid: _,
            log: _,
        } = read_conn_journal_info(heap, index, resolve)?;
        if why != SIFT_CONN_OK {
            *out = why;
            return Ok(());
        }
        if xid_is_normal(trim) && xid_precedes(snap_xmin, trim) {
            *out = ConnWhy::Trimmed as i32;
            return Ok(());
        }
        *stamp = SiftConnStampC {
            lineage,
            xmin: snap_xmin,
            reserved: 0,
        };
        if !gen_out.is_null() {
            let mut ok = false;
            sift_r3_conn_gen_of(index, gen_out, &mut ok)?;
        }
        *out = SIFT_CONN_OK;
        Ok(())
    }
}
pub unsafe fn sift_rs_conn_gen(
    index: *mut HostRel,
    gen_out: *mut SiftConnGenC,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_r3_conn_gen_of(index, gen_out, out) }
}
pub unsafe fn sift_rs_conn_vouches(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: &SiftConnStampC,
    snap: *mut HostSnap,
    out: *mut c_int,
) -> Result<(), SiftError> {
    let (why, _, _) = unsafe { conn_vouch_impl(heap, index, stamp, snap)? };
    unsafe { *out = why };
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsConnChangedArgs {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub stamp: *const SiftConnStampC,
    pub snap: *mut HostSnap,
    pub cap: u32,
    pub adds: bool,
    pub mode: c_int,
    pub tags: *mut SiftConnTagsC,
    pub keys_out: *mut SiftConnKeysC,
    pub out: *mut c_int,
}
pub unsafe fn sift_rs_conn_changed(
    SiftRsConnChangedArgs {
        heap,
        index,
        stamp,
        snap,
        cap,
        adds,
        mode,
        tags,
        keys_out,
        out,
    }: SiftRsConnChangedArgs,
) -> Result<(), SiftError> {
    unsafe {
        let why = conn_changed_impl(ConnChangedImplArgs {
            heap,
            index,
            stamp: &*stamp,
            snap,
            cap,
            adds,
            mode,
            tags,
            out: keys_out,
        })?;
        *out = why;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_conn: sift_pg_base::FnTable<37> = sift_pg_base::FnTable([
    decl::sift_conn_integer_type as *const ::core::ffi::c_void,
    decl::sift_conn_specs_free as *const ::core::ffi::c_void,
    pg::cpg::sift_conn_connect as *const ::core::ffi::c_void,
    pg::cpg::sift_conn_relation_oid as *const ::core::ffi::c_void,
    pg::cpg::sift_conn_text as *const ::core::ffi::c_void,
    pg::io::sift_conn_added_row as *const ::core::ffi::c_void,
    pg::io::sift_conn_build_children as *const ::core::ffi::c_void,
    pg::io::sift_conn_children as *const ::core::ffi::c_void,
    pg::io::sift_conn_depend as *const ::core::ffi::c_void,
    pg::io::sift_conn_ended_row as *const ::core::ffi::c_void,
    pg::io::sift_conn_index_column as *const ::core::ffi::c_void,
    pg::io::sift_conn_is_consumer_edge as *const ::core::ffi::c_void,
    pg::io::sift_conn_journal_on as *const ::core::ffi::c_void,
    pg::io::sift_conn_journal_tagatt as *const ::core::ffi::c_void,
    pg::io::sift_conn_parent_key as *const ::core::ffi::c_void,
    pg::io::sift_conn_record as *const ::core::ffi::c_void,
    pg::io::sift_conn_specs as *const ::core::ffi::c_void,
    pg::walk::sift_conn_auto as *const ::core::ffi::c_void,
    pg::walk::sift_conn_changed_by as *const ::core::ffi::c_void,
    pg::walk::sift_conn_enable as *const ::core::ffi::c_void,
    pg::walk::sift_conn_horizon as *const ::core::ffi::c_void,
    pg::walk::sift_conn_leaves as *const ::core::ffi::c_void,
    pg::walk::sift_conn_resolve as *const ::core::ffi::c_void,
    pg::walk::sift_conn_tags as *const ::core::ffi::c_void,
    pg::walk::sift_conn_take as *const ::core::ffi::c_void,
    pg::walk::sift_conn_vouches as *const ::core::ffi::c_void,
    pg::walk::sift_f1_found_leaf as *const ::core::ffi::c_void,
    pg::fill::sift_conn_fill_begin as *const ::core::ffi::c_void,
    pg::fill::sift_conn_fill_end as *const ::core::ffi::c_void,
    pg::fill::sift_conn_probe_begin_on as *const ::core::ffi::c_void,
    pg::fill::sift_conn_probe_close as *const ::core::ffi::c_void,
    pg::fill::sift_conn_probe_key as *const ::core::ffi::c_void,
    pg::fill::sift_conn_probe_open as *const ::core::ffi::c_void,
    pg::fill::sift_conn_probe_reads as *const ::core::ffi::c_void,
    pg::fill::sift_conn_rows_of as *const ::core::ffi::c_void,
    pg::fill::sift_conn_scan_pairs as *const ::core::ffi::c_void,
    pg::fill::sift_conn_slot_word as *const ::core::ffi::c_void,
]);
