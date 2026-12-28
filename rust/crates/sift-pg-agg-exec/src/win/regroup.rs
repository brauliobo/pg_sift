use crate::abi::vec::CSiftStrView;
use crate::common::make_strview;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_agg_exec::win::regroup::{
    CELL_VALUE, RegroupOrdKey, VEC_STRVIEW, WinRegroup, regroup_fits, seal_cell_states,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::{VEC_LEN, VEC_WORDS};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRegroupOrdKey {
    pub slot: c_int,
    pub desc: bool,
    pub nulls_first: bool,
    pub non_c_coll: bool,
}
pub unsafe fn sift_rs_win_rg_fits(
    types: *const u32,
    ncols: c_int,
    n_part: c_int,
    rows: f64,
    groups: f64,
    keep: u64,
    max_bytes: u64,
) -> bool {
    if ncols < 0 || (ncols > 0 && types.is_null()) {
        return false;
    }
    let ts = if ncols == 0 {
        &[]
    } else {
        unsafe { opt_slice(types, ncols as usize) }
    };
    regroup_fits(ts, n_part.max(0) as usize, rows, groups, keep, max_bytes)
}
#[derive(Debug)]
pub struct SiftRsWinRgNewArgs {
    pub types: *const u32,
    pub ncols: c_int,
    pub n_part: c_int,
    pub ord: *const CRegroupOrdKey,
    pub n_ord: c_int,
    pub keep: u64,
    pub max_bytes: u64,
    pub max_rows_limit: u64,
    pub max_groups_limit: u64,
}
pub unsafe fn sift_rs_win_rg_new(
    SiftRsWinRgNewArgs {
        types,
        ncols,
        n_part,
        ord,
        n_ord,
        keep,
        max_bytes,
        max_rows_limit,
        max_groups_limit,
    }: SiftRsWinRgNewArgs,
) -> *mut WinRegroup {
    let (ts, ords) = unsafe {
        let ts = if ncols <= 0 || types.is_null() {
            Vec::new()
        } else {
            opt_slice(types, ncols as usize).to_vec()
        };
        let ords = if n_ord <= 0 || ord.is_null() {
            Vec::new()
        } else {
            opt_slice(ord, n_ord as usize)
                .iter()
                .map(|o| RegroupOrdKey {
                    slot: o.slot as usize,
                    desc: o.desc,
                    nulls_first: o.nulls_first,
                    non_c_coll: o.non_c_coll,
                })
                .collect()
        };
        (ts, ords)
    };
    let rg = WinRegroup::new(
        ts,
        n_part.max(0) as usize,
        ords,
        keep,
        max_bytes,
        max_rows_limit as usize,
        max_groups_limit as usize,
    );
    Box::into_raw(Box::new(rg))
}
pub unsafe extern "C" fn sift_rs_win_rg_drop(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<WinRegroup>()) });
    }
}
#[derive(Debug)]
pub struct SiftRsWinRgPushRowArgs {
    pub p: *mut WinRegroup,
    pub tag: u64,
    pub key: *const i64,
    pub nulls: *const bool,
    pub genkey_bytes: u64,
    pub states: *const u8,
    pub cells: *const *const u8,
    pub extra_datum_bytes: u64,
}
pub unsafe fn sift_rs_win_rg_push_row(
    SiftRsWinRgPushRowArgs {
        p,
        tag,
        key,
        nulls,
        genkey_bytes,
        states,
        cells,
        extra_datum_bytes,
    }: SiftRsWinRgPushRowArgs,
) -> bool {
    unsafe {
        let (rg, key_s, nulls_s, states_s, cells_s) = {
            let rg = &mut *p;
            let (n_part, ncols) = (rg.n_part, rg.ncols);
            (
                rg,
                opt_slice(key, n_part),
                opt_slice(nulls, n_part),
                opt_slice(states, ncols),
                opt_slice(cells, ncols),
            )
        };
        let Some(gid) = rg.group_of(key_s, nulls_s, genkey_bytes) else {
            return false;
        };
        let mut raw_cells = [&[][..]; 64];
        let mut str_slices = [&[][..]; 64];
        let nc = rg.ncols;
        for c in 0..nc {
            if states_s[c] != CELL_VALUE {
                continue;
            }
            if rg.types[c] == VEC_STRVIEW {
                let sv = &*cells_s[c].cast::<CSiftStrView>();
                str_slices[c] = sv.as_bytes();
            } else {
                raw_cells[c] = opt_slice(cells_s[c], rg.esz[c]);
            }
        }
        rg.push_row(
            tag,
            gid,
            states_s,
            &raw_cells[..nc],
            &str_slices[..nc],
            extra_datum_bytes,
        );
        true
    }
}
pub(super) fn drain_to_spill(
    rg: &mut WinRegroup,
    mut put: impl FnMut(u64, *const u8, *const *const c_char) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let nc = rg.ncols;
    let n = rg.nrows();
    let mut states = [0u8; 64];
    let mut svs = [CSiftStrView::empty(); 64];
    let mut ptrs = [ptr::null::<c_char>(); 64];
    for i in 0..n {
        for c in 0..nc {
            states[c] = rg.valid[c][i];
            if rg.types[c] == VEC_STRVIEW {
                svs[c] = if states[c] == CELL_VALUE {
                    make_strview(rg.str_bytes_at(c, i))
                } else {
                    CSiftStrView::empty()
                };
                ptrs[c] = ptr::from_ref(&svs[c]).cast::<c_char>();
            } else {
                ptrs[c] = rg.raw_cell_at(c, i).as_ptr().cast::<c_char>();
            }
        }
        put(rg.tags[i], states.as_ptr(), ptrs.as_ptr())?;
    }
    rg.clear_for_spill();
    Ok(())
}
pub unsafe fn sift_rs_win_rg_memory_batch(
    rg: &mut WinRegroup,
    obuf: *const *mut u8,
    ostate: *const *mut u8,
    opart: *mut i64,
    otag: *mut u64,
) -> u32 {
    unsafe {
        let rem = rg.nrows().saturating_sub(rg.pos);
        let m = rem.min(VEC_LEN);
        if m == 0 {
            return 0;
        }
        let (nc, pos0) = (rg.ncols, rg.pos);
        {
            let obufs = opt_slice(obuf, nc);
            let ostates = opt_slice(ostate, nc);
            let opart_s = opt_slice_mut(opart, m);
            let otag_s = opt_slice_mut(otag, m);
            for c in 0..nc {
                let esz = rg.esz[c];
                let st_dst = opt_slice_mut(ostates[c], m);
                if rg.types[c] == VEC_STRVIEW {
                    let sv_dst = opt_slice_mut(obufs[c].cast::<CSiftStrView>(), m);
                    for i in 0..m {
                        let row = rg.order[pos0 + i] as usize;
                        let st = rg.valid[c][row];
                        st_dst[i] = st;
                        sv_dst[i] = if st == CELL_VALUE {
                            make_strview(rg.str_bytes_at(c, row))
                        } else {
                            CSiftStrView::empty()
                        };
                    }
                } else {
                    let dst = opt_slice_mut(obufs[c], m * esz);
                    for i in 0..m {
                        let row = rg.order[pos0 + i] as usize;
                        st_dst[i] = rg.valid[c][row];
                        dst[i * esz..(i + 1) * esz].copy_from_slice(rg.raw_cell_at(c, row));
                    }
                }
            }
            for i in 0..m {
                let row = rg.order[pos0 + i] as usize;
                opart_s[i] = i64::from(rg.gids[row]);
                otag_s[i] = rg.tags[row];
            }
        }
        rg.pos += m;
        m as u32
    }
}
pub unsafe fn sift_rs_win_rg_spill_peers(
    p: *mut WinRegroup,
    peer_cols: *const *const i64,
    m: u32,
    opart: *mut i64,
) {
    let m_u = m as usize;
    if m_u == 0 {
        return;
    }
    let (rg, opart_s, cols) = unsafe {
        let rg = &mut *p;
        let ptrs = opt_slice(peer_cols, rg.n_part);
        let mut cols = [&[][..]; 64];
        for (k, &cp) in ptrs.iter().enumerate() {
            cols[k] = opt_slice(cp, m_u);
        }
        (rg, opt_slice_mut(opart, m_u), cols)
    };
    let np = rg.n_part;
    rg.advance_spill_peers(&cols[..np], m_u, opart_s);
}
#[derive(Debug)]
pub struct SiftRsWinRgSealVecArgs {
    pub data: *mut c_void,
    pub ostate: *const u8,
    pub m: u32,
    pub vtype: u32,
    pub scale: i16,
    pub valid_words: *mut u64,
    pub nan_words: *mut u64,
    pub out_vec: *mut CSiftVec,
}
pub unsafe fn sift_rs_win_rg_seal_vec(
    SiftRsWinRgSealVecArgs {
        data,
        ostate,
        m,
        vtype,
        scale,
        valid_words,
        nan_words,
        out_vec,
    }: SiftRsWinRgSealVecArgs,
) {
    let (states, valid, nan, out) = unsafe {
        (
            opt_slice(ostate, m as usize),
            opt_slice_mut(valid_words, VEC_WORDS),
            opt_slice_mut(nan_words, VEC_WORDS),
            &mut *out_vec,
        )
    };
    let (all_valid, has_nan) = seal_cell_states(states, valid, nan);
    *out = CSiftVec {
        data,
        valid: if all_valid {
            ptr::null_mut()
        } else {
            valid_words
        },
        sel: ptr::null_mut(),
        len: m as u16,
        all_valid,
        dense: true,
        r#type: vtype,
        scale,
        dict: ptr::null(),
        nan: if has_nan { nan_words } else { ptr::null_mut() },
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
}
