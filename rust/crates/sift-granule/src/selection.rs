#[derive(Clone, Copy, Debug)]
pub enum Validity<'a> {
    All,
    None,
    Bitmap(&'a [u8]),
}

impl Validity<'_> {
    #[inline]
    pub fn contains(self, row: usize) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Bitmap(bits) => bits[row / 8] & (1 << (row % 8)) != 0,
        }
    }

    pub fn rank(self, word: &mut i32, rank: &mut i32, row: i32) -> i32 {
        let bits = match self {
            Self::All => return row,
            Self::None => return 0,
            Self::Bitmap(bits) => bits,
        };
        let target = row >> 6;
        if *word > target {
            *word = 0;
            *rank = 0;
        }
        while *word < target {
            let off = *word as usize * 8;
            let mut bytes = [0; 8];
            bytes.copy_from_slice(&bits[off..off + 8]);
            *rank += u64::from_ne_bytes(bytes).count_ones() as i32;
            *word += 1;
        }
        let rem = row & 63;
        if rem == 0 {
            return *rank;
        }
        let tail = &bits[target as usize * 8..];
        let n = tail.len().min(8);
        let mut bytes = [0; 8];
        bytes[..n].copy_from_slice(&tail[..n]);
        *rank + (u64::from_ne_bytes(bytes) & ((1u64 << rem) - 1)).count_ones() as i32
    }

    pub fn decode_points<T: Copy + Default, E>(
        self,
        rows: &[u16],
        out: &mut [T],
        nulls: &mut [bool],
        decode: impl FnOnce(&[u32], &mut [T]) -> Result<(), E>,
    ) -> Result<(), E> {
        let (mut word, mut rank) = (0, 0);
        if let &[row] = rows {
            nulls[0] = !self.contains(usize::from(row));
            if nulls[0] {
                out[0] = T::default();
                return Ok(());
            }
            let index = self.rank(&mut word, &mut rank, i32::from(row)) as u32;
            return decode(&[index], out);
        }
        let mut indices = Vec::with_capacity(rows.len());
        for (&row, null) in rows.iter().zip(nulls.iter_mut()) {
            *null = !self.contains(usize::from(row));
            if !*null {
                indices.push(self.rank(&mut word, &mut rank, i32::from(row)) as u32);
            }
        }
        decode(&indices, &mut out[..indices.len()])?;
        expand(indices.len(), out, nulls);
        Ok(())
    }

    pub fn expand_column<T: Copy + Default>(self, count: usize, out: &mut [T], nulls: &mut [bool]) {
        if matches!(self, Self::All) {
            nulls.fill(false);
            return;
        }
        for (i, null) in nulls.iter_mut().enumerate() {
            *null = !self.contains(i);
        }
        expand(count, out, nulls);
    }
}

fn expand<T: Copy + Default>(mut count: usize, out: &mut [T], nulls: &[bool]) {
    for (i, &null) in nulls.iter().enumerate().rev() {
        out[i] = if null {
            T::default()
        } else {
            count -= 1;
            out[count]
        };
    }
}
