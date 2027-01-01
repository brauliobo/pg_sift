use crate::abi::vec::CSiftStrView;
use crate::common::make_strview;
use core::ptr;
use sift_agg_exec::win::regroup::{CELL_VALUE, VEC_STRVIEW, WinRegroup};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub(super) fn drain_to_spill(
    rg: &mut WinRegroup,
    mut put: impl FnMut(u64, &[u8], &[&[u8]]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let nc = rg.ncols;
    let n = rg.nrows();
    let mut states = [0u8; 64];
    let mut svs = [CSiftStrView::empty(); 64];
    for i in 0..n {
        let mut cells = [&[][..]; 64];
        for (c, sv) in svs[..nc].iter_mut().enumerate() {
            states[c] = rg.valid[c][i];
            if states[c] != CELL_VALUE {
                continue;
            }
            cells[c] = if rg.types[c] == VEC_STRVIEW {
                *sv = make_strview(rg.str_bytes_at(c, i));
                unsafe { opt_slice(ptr::from_ref(sv).cast(), size_of::<CSiftStrView>()) }
            } else {
                rg.raw_cell_at(c, i)
            };
        }
        put(rg.tags[i], &states[..nc], &cells[..nc])?;
    }
    rg.clear_for_spill();
    Ok(())
}
