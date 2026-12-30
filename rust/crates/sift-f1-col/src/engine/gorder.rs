#[derive(Debug)]
pub struct UnitColumn {
    pub att: i16,
    pub leaf: i32,
    pub typid: u32,
}

#[derive(Debug, Default)]
pub struct UnitColumns(Vec<UnitColumn>);

impl UnitColumns {
    pub fn add<E>(
        &mut self,
        att: i16,
        resolve: impl FnOnce() -> Result<Option<(i32, u32)>, E>,
    ) -> Result<bool, E> {
        if self.0.iter().any(|column| column.att == att) {
            return Ok(true);
        }
        let Some((leaf, typid)) = resolve()? else {
            return Ok(false);
        };
        self.0.push(UnitColumn { att, leaf, typid });
        Ok(true)
    }

    pub fn as_slice(&self) -> &[UnitColumn] {
        &self.0
    }
}
