pub(crate) mod fused_dist;
pub(crate) mod par;
pub(crate) mod par_batch;
pub(crate) mod pre_reduce;
mod pre_reduce_acc;
pub(crate) mod try_gran;
pub(crate) mod try_gran_exec;

use crate::preagg::scope::CSiftKeyDict;
use crate::two::core::abi::{CTwoKeyValue, TWO_SVEC_BOOL, TWO_SVEC_I32, TWO_SVEC_STRVIEW, vstr_make};

crate::scan::pg_safe_fns! {
    /// # Safety
    /// A supplied dictionary owns its offsets and bytes through the last use of the key.
    pub native_attr(ty: u32, dict: Option<&CSiftKeyDict>, value: i64) -> Option<CTwoKeyValue> => {
    let word = match ty {
        TWO_SVEC_STRVIEW => {
            let d = &dict?.d;
            let code = usize::try_from(value).ok().filter(|&i| i < d.n as usize)?;
            // SAFETY: dictionary owns `d.n + 1` offsets and `offsets.last()` bytes.
            let slice = {
                let offsets = sift_pg_base::guard::opt_slice(d.off, d.n as usize + 1);
                let start = *offsets.get(code)? as usize;
                let end = *offsets.get(code + 1)? as usize;
                let bytes = sift_pg_base::guard::opt_slice(d.bytes.cast::<u8>(), *offsets.last()? as usize);
                bytes.get(start..end)?
            };
            return Some(vstr_make(slice));
        }
        TWO_SVEC_I32 => u64::from(value as u32),
        TWO_SVEC_BOOL => u64::from(value != 0),
        _ => value as u64,
    };
    Some(CTwoKeyValue { words: [word, 0] })
    };
}
