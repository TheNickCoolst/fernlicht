//! Input injection client (stub).

use sr_core::{Error, Result};

#[derive(Default)]
pub struct MouseCoalescer {
    enabled: bool,
}

impl MouseCoalescer {
    pub fn new() -> Self {
        Self { enabled: false }
    }

    pub fn enable(&mut self) -> Result<()> {
        if self.enabled {
            return Err(Error::invalid_state("injector already enabled"));
        }
        self.enabled = true;
        Ok(())
    }

    pub fn disable(&mut self) -> Result<()> {
        self.enabled = false;
        Ok(())
    }
}
