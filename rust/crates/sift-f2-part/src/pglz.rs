//! Reads the compression PostgreSQL has built in.

/// Decompresses `src` when it holds exactly `len` bytes.
pub(crate) fn decompress(mut src: &[u8], len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let control = *src.split_off_first()?;
        for item in 0..8 {
            if src.is_empty() || out.len() == len {
                break;
            }
            if control >> item & 1 == 0 {
                out.push(*src.split_off_first()?);
                continue;
            }
            let (high, low) = (*src.split_off_first()?, *src.split_off_first()?);
            let extra = if high & 15 == 15 { *src.split_off_first()? } else { 0 };
            let back = usize::from(high >> 4) << 8 | usize::from(low);
            let from = out.len().checked_sub(back).filter(|_| back > 0)?;
            let run = (usize::from(high & 15) + 3 + usize::from(extra)).min(len - out.len());
            for at in from..from + run {
                out.push(out[at]);
            }
        }
    }
    src.is_empty().then_some(out)
}
