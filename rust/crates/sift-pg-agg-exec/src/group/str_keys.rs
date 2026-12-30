use crate::abi::vec::SVEC_DICT32;
use crate::group::cmp::{CSiftCompact, sstr_put};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::VecView;
use core::ffi::c_void;
use core::ptr;
use sift_agg_group::keytab::{
    compact_str_find_off, compact_str_probe, compact_str_tag, hash_dict32_compact_batch,
};
#[inline]
pub unsafe fn sstr_upsert(c: &mut CSiftCompact, h32: u32, bytes: &[u8]) -> *mut u64 {
    unsafe {
        let (tab_words, arena_used) = ((c.cap as usize) * 2, c.intern.used);
        let (base, is_empty) = {
            let tab = crate::guard::opt_slice(c.tab, tab_words);
            let arena = if arena_used == 0 || c.intern.arena.is_null() {
                &[]
            } else {
                crate::guard::opt_slice(c.intern.arena.cast::<u8>(), arena_used)
            };
            compact_str_probe(
                tab,
                c.mask,
                c.cw as usize,
                c.cshift as u32,
                arena,
                h32,
                bytes,
            )
        };
        if is_empty {
            let off = c.intern.used as u64;
            if !sstr_put(c, bytes.as_ptr().cast(), bytes.len() as u32) {
                return ptr::null_mut();
            }
            let s = c.tab.add(base);
            *s = u64::from(h32) | (off << 32);
            *s.add(1) = bytes.len() as u64;
            c.count += 1;
        }
        c.tab.add(base)
    }
}
pub unsafe fn sstr_batch(c: *mut CSiftCompact, g_raw: *mut c_void, kv: &CSiftVec, n: u16) {
    unsafe {
        let n_u = usize::from(n);
        let (t, vec, sel, hashes) = {
            let g_base = g_raw.cast::<u8>();
            (
                &mut *c,
                kv,
                {
                    let ptr: *const u16 = g_base.add(1472).cast();
                    crate::guard::opt_slice(ptr, n_u)
                },
                {
                    let ptr: *mut u64 = g_base.add(5584).cast();
                    crate::guard::opt_slice_mut(ptr, n_u)
                },
            )
        };
        let max_row = sel
            .iter()
            .copied()
            .map(usize::from)
            .max()
            .map_or(0, |m| m + 1);
        let vv = VecView::with_len(vec, max_row);
        let valid = vv.valid();
        if vv.ty() == SVEC_DICT32 {
            let Some(dict) = vv.dict() else {
                return;
            };
            let dn = dict.len();
            let dict_off = dict.offsets();
            let dict_bytes = dict.bytes();
            let codes = vv.u32s();
            let code_ent = crate::guard::opt_slice_mut(t.code_ent, dn);
            hash_dict32_compact_batch(
                sel,
                vec.all_valid,
                valid,
                codes,
                dict_off,
                dict_bytes,
                code_ent,
                hashes,
            );
            let (cw, cshift, cinc) = (t.cw as usize, t.cshift as u32, t.cinc);
            for (k, &h) in hashes.iter().enumerate() {
                let s = if h == 0 {
                    t.null_group.as_mut_ptr()
                } else {
                    let h32 = h as u32;
                    let code = codes[usize::from(sel[k])] as usize;
                    let ent = code_ent[code];
                    if (ent >> 32) != 0 {
                        let base = {
                            let tab = crate::guard::opt_slice(t.tab, (t.cap as usize) * 2);
                            compact_str_find_off(
                                tab,
                                t.mask,
                                cw,
                                cshift,
                                h32,
                                ((ent >> 32) as u32) - 1,
                            )
                        };
                        t.tab.add(base)
                    } else {
                        let slot = sstr_upsert(t, h32, dict.entry(code));
                        let sl_off = ((*slot) >> 32) as u32;
                        code_ent[code] = u64::from(h32) | (u64::from(sl_off + 1) << 32);
                        t.map_filled += 1;
                        slot
                    }
                };
                *s.add(cw) = (*s.add(cw)).wrapping_add(cinc);
            }
            return;
        }
        let views = vv.strviews();
        for (k, &r16) in sel.iter().enumerate() {
            let r = usize::from(r16);
            if !vv.is_valid(r) {
                hashes[k] = 0;
                continue;
            }
            let bytes = views[r].as_bytes();
            hashes[k] = u64::from(compact_str_tag(bytes));
        }
        let (cw, cinc) = (t.cw as usize, t.cinc);
        for (k, &h) in hashes.iter().enumerate() {
            let s = if h == 0 {
                t.null_group.as_mut_ptr()
            } else {
                let r = usize::from(sel[k]);
                {
                    let bytes = views[r].as_bytes();
                    sstr_upsert(t, h as u32, bytes)
                }
            };
            *s.add(cw) = (*s.add(cw)).wrapping_add(cinc);
        }
    }
}
