use sift_host::SiftError;

pub trait SourceBuffer {
    fn grow(&mut self, len: usize) -> Result<&mut [u8], SiftError>;
}

fn is_ascii_sep(c: &u8) -> bool {
    c.is_ascii() && !c.is_ascii_alphanumeric()
}

pub fn source_chunk<'a>(
    remaining: usize,
    buf: &'a mut [u8],
    long: &'a mut impl SourceBuffer,
    mut read: impl FnMut(usize, &mut [u8]) -> Result<(), SiftError>,
) -> Result<&'a [u8], SiftError> {
    let take = remaining.min(buf.len());
    read(0, &mut buf[..take])?;
    if take == remaining || take == 0 {
        return Ok(&buf[..take]);
    }
    if let Some(sep) = buf.iter().rposition(is_ascii_sep) {
        return Ok(&buf[..=sep]);
    }
    let mut cut = remaining;
    long.grow(2 * take)?[..take].copy_from_slice(buf);
    for offset in (take..remaining).step_by(take) {
        let end = remaining.min(offset + take);
        let next = &mut long.grow(end)?[offset..end];
        read(offset, next)?;
        if let Some(sep) = next.iter().position(is_ascii_sep) {
            cut = offset + sep + 1;
            break;
        }
    }
    Ok(&long.grow(cut)?[..cut])
}
