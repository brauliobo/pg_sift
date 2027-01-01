use sift_host::SiftError;
use sift_page::ByteSource;

/// The most bytes of a number.
const LONGEST: usize = 10;

fn endless() -> SiftError {
    SiftError::invariant("sift: a number in a temporary file does not end")
}

/// Reads bytes and numbers in order through a buffer.
#[derive(Debug)]
pub(super) struct Input<R> {
    source: R,
    next: u64,
    buf: Box<[u8]>,
    at: usize,
    end: usize,
}

impl<R: ByteSource> Input<R> {
    pub(super) fn new(source: R, memory: usize) -> Self {
        Self { source, next: 0, buf: vec![0; memory].into(), at: 0, end: 0 }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.at == self.end && self.next == self.source.len()
    }

    pub(super) fn byte(&mut self) -> Result<u8, SiftError> {
        if self.at == self.end {
            self.fill()?;
        }
        self.at += 1;
        Ok(self.buf[self.at - 1])
    }

    pub(super) fn number(&mut self) -> Result<u64, SiftError> {
        let mut value = 0;
        // a number that is whole in the buffer needs no look at its end for each byte
        if let Some(bytes) = self.buf[..self.end].get(self.at..self.at + LONGEST) {
            for (i, &byte) in bytes.iter().enumerate() {
                value |= u64::from(byte & 0x7f) << (7 * i);
                if byte & 0x80 == 0 {
                    self.at += i + 1;
                    return Ok(value);
                }
            }
            return Err(endless());
        }
        for i in 0..LONGEST {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(endless())
    }

    pub(super) fn exact(&mut self, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            if self.at == self.end {
                self.fill()?;
            }
            let (now, later) = dst.split_at_mut(dst.len().min(self.end - self.at));
            now.copy_from_slice(&self.buf[self.at..][..now.len()]);
            self.at += now.len();
            dst = later;
        }
        Ok(())
    }

    fn fill(&mut self) -> Result<(), SiftError> {
        let len = (self.source.len() - self.next).min(self.buf.len() as u64) as usize;
        if len == 0 {
            return Err(SiftError::invariant("sift: a temporary file ends too early"));
        }
        self.source.read(self.next, &mut self.buf[..len])?;
        self.next += len as u64;
        (self.at, self.end) = (0, len);
        Ok(())
    }
}
