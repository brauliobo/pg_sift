use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::CSiftAggSlot64;
use crate::c::sift_host_free;
use crate::consts::{SAGG_AVG, SAGG_SUM};
use crate::group::compact::{CompactGroups, state_words};
use crate::group::fast::{CSiftInlineKey16, sift_pack_get};
use core::ffi::c_int;
use core::ptr;
use sift_abi::acc::Acc;
use sift_agg_group::keytab::{compact_inline_upsert_key, compact_strk_slot_key};
/// The state of each aggregate of the group in the slot `at`.
pub fn compact_states(c: &CompactGroups, calls: &[CSiftAggCall], at: usize, acc: &mut [Acc]) {
    let slot = c.table.slot(at);
    let count = c.table.layout.count(slot) as i64;
    for ((acc, call), &state_at) in acc.iter_mut().zip(calls).zip(&*c.state_at) {
        let Ok(state_at) = usize::try_from(state_at) else {
            *acc = Acc { n: count, v0: 0, v1: 0, aux: 0 };
            continue;
        };
        let words = state_words(call) as usize;
        let mut state = [0; 4];
        state[..words].copy_from_slice(&slot[state_at..][..words]);
        *acc = Acc::from_words(state);
        if words == 2 && (call.kind == SAGG_SUM || call.kind == SAGG_AVG) {
            acc.v1 = if (acc.v0 as i64) < 0 { -1 } else { 0 };
        }
    }
}
/// Key column `i` of the group in the slot `at`: its value, or the number of its text. `None` for a null.
pub fn compact_key(c: &CompactGroups, at: usize, i: usize) -> Option<i64> {
    let slot = c.table.slot(at);
    let layout = &c.table.layout;
    if layout.kw == 1 {
        return (at != c.table.null_group()).then_some(slot[0] as i64);
    }
    if let Some(text_key) = c.text_key {
        let (value, present) = compact_strk_slot_key(&slot[..layout.kw], i, text_key);
        return present.then_some(value);
    }
    let key = CSiftInlineKey16 { u64s: [slot[0], slot[1] & layout.last_mask] };
    let mut value = 0;
    // SAFETY: a key of two inline words was packed by this specification.
    unsafe { sift_pack_get(c.pack()?, &key, i as c_int, &mut value) }.then_some(value)
}
/// The text key of the group in the slot `at`, which [`compact_key`] gave the number `id`.
pub fn compact_text(c: &CompactGroups, at: usize, id: i64) -> &[u8] {
    if c.table.layout.strm { c.table.own_text(at) } else { c.table.text(id as u32) }
}
pub(crate) unsafe fn compact_upsert(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    c: &CompactGroups,
    at: usize,
) -> Result<*mut CSiftAggSlot64, sift_host::SiftError> {
    use crate::hash::table::{reserve, upsert_batch};
    unsafe {
        let set = &mut *set;
        let ht = &mut set.ht;
        reserve(ht, 1)?;
        let Some(text_key) = c.text_key else {
            let (slot, layout) = (c.table.slot(at), &c.table.layout);
            let second = if layout.kw > 1 { slot[1] } else { 0 };
            let is_null = at == c.table.null_group();
            let (key, hash) = compact_inline_upsert_key(layout.kw as c_int, layout.cnt_hi, is_null, slot[0], second);
            let mut result = ptr::null_mut();
            upsert_batch(ht, &hash, &key, 1, &mut result)?;
            return Ok(result);
        };
        let buf = &raw mut (*g).kbuf;
        (*buf).len = 0;
        let mut nulls = 0;
        for i in 0..set.nk as usize {
            let Some(value) = compact_key(c, at, i) else {
                nulls |= 1u64 << i;
                continue;
            };
            if i == text_key {
                let text = compact_text(c, at, value);
                crate::leaf::append_text_key(buf, text.as_ptr(), text.len() as u32)?;
            } else {
                crate::leaf::append_bytes(buf, &value.to_ne_bytes())?;
            }
        }
        crate::spill::group::insert_wide(ht, &*buf, nulls)
    }
}
pub unsafe fn group_compact_bytes(set_raw: *const CAggSet) -> u64 {
    unsafe { (*set_raw).compact().map_or(0, CompactGroups::bytes) }
}
pub unsafe fn group_compact_free(set_raw: *mut CAggSet) {
    unsafe {
        let groups = (*set_raw).take_compact();
        if let Some(c) = groups.as_mut() {
            c.free();
            sift_host_free(groups);
        }
    }
}
