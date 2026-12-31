//! Decodes a compressed value of PostgreSQL from a stream, without holding the value in memory.
use sift_host::SiftError;

const BLOCK: usize = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compression {
    Pglz,
    Lz4,
}

enum Stop {
    Corrupt,
    Failed(SiftError),
}

impl From<SiftError> for Stop {
    fn from(error: SiftError) -> Self {
        Self::Failed(error)
    }
}

/// The last bytes of the value, enough for the longest distance of a match and for the block that is being filled.
struct Decoder<R, W> {
    read: R,
    write: W,
    ring: Vec<u8>,
    at: usize,
    len: usize,
}

impl<R, W> Decoder<R, W>
where
    R: FnMut(&mut [u8]) -> Result<bool, SiftError>,
    W: FnMut(&[u8]) -> Result<(), SiftError>,
{
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], Stop> {
        let mut bytes = [0; N];
        if (self.read)(&mut bytes)? { Ok(bytes) } else { Err(Stop::Corrupt) }
    }

    fn check_room(&self, count: usize) -> Result<(), Stop> {
        if count > self.len - self.at { Err(Stop::Corrupt) } else { Ok(()) }
    }

    fn advance(&mut self, count: usize) -> Result<(), Stop> {
        self.at += count;
        let partial = self.at % BLOCK;
        if partial == 0 || self.at == self.len {
            let size = if partial == 0 { BLOCK } else { partial };
            let start = (self.at - size) % self.ring.len();
            (self.write)(&self.ring[start..start + size])?;
        }
        Ok(())
    }

    fn literals(&mut self, mut count: usize) -> Result<(), Stop> {
        self.check_room(count)?;
        while count > 0 {
            let (start, step) = (self.at % self.ring.len(), count.min(BLOCK - self.at % BLOCK));
            if !(self.read)(&mut self.ring[start..start + step])? {
                return Err(Stop::Corrupt);
            }
            self.advance(step)?;
            count -= step;
        }
        Ok(())
    }

    fn repeat(&mut self, distance: usize, mut count: usize) -> Result<(), Stop> {
        self.check_room(count)?;
        if distance == 0 || distance > self.at {
            return Err(Stop::Corrupt);
        }
        let mask = self.ring.len() - 1;
        while count > 0 {
            let step = count.min(BLOCK - self.at % BLOCK);
            for to in self.at..self.at + step {
                self.ring[to & mask] = self.ring[(to - distance) & mask];
            }
            self.advance(step)?;
            count -= step;
        }
        Ok(())
    }

    fn pglz(&mut self) -> Result<(), Stop> {
        while self.at < self.len {
            let [control] = self.bytes()?;
            for bit in 0..8 {
                if self.at == self.len {
                    break;
                }
                if control >> bit & 1 == 0 {
                    self.literals(1)?;
                    continue;
                }
                let [high, low] = self.bytes()?;
                let mut count = usize::from(high & 15) + 3;
                if count == 18 {
                    let [more] = self.bytes()?;
                    count += usize::from(more);
                }
                self.repeat(usize::from(high >> 4) << 8 | usize::from(low), count)?;
            }
        }
        Ok(())
    }

    fn lz4_count(&mut self, half: u8) -> Result<usize, Stop> {
        let mut count = usize::from(half);
        let mut more = half == 15;
        while more {
            let [next] = self.bytes()?;
            count += usize::from(next);
            self.check_room(count)?;
            more = next == 255;
        }
        Ok(count)
    }

    fn lz4(&mut self) -> Result<(), Stop> {
        let mut repeated = false;
        loop {
            let [token] = self.bytes()?;
            let literals = self.lz4_count(token >> 4)?;
            self.literals(literals)?;
            if self.at == self.len {
                return if repeated && literals < 5 { Err(Stop::Corrupt) } else { Ok(()) };
            }
            let distance = usize::from(u16::from_le_bytes(self.bytes()?));
            let count = self.lz4_count(token & 15)? + 4;
            self.repeat(distance, count)?;
            repeated = true;
        }
    }
}

/// Decodes a value of `len` bytes. `read` fills a buffer, or returns false when the input ends before it is full.
/// `write` gets the value in blocks of a page. Returns false when the input is not a value of this length.
pub fn decode(
    compression: Compression,
    len: usize,
    read: impl FnMut(&mut [u8]) -> Result<bool, SiftError>,
    write: impl FnMut(&[u8]) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    let ring = vec![0; if compression == Compression::Pglz { BLOCK } else { 1 << 16 }];
    let mut decoder = Decoder { read, write, ring, at: 0, len };
    let decoded = match compression {
        Compression::Pglz => decoder.pglz(),
        Compression::Lz4 => decoder.lz4(),
    };
    match decoded {
        Ok(()) => Ok(!(decoder.read)(&mut [0])?),
        Err(Stop::Corrupt) => Ok(false),
        Err(Stop::Failed(error)) => Err(error),
    }
}
