//! Linux input (stub without libc).

use sr_core::{InputEvent, InputInjector, Result};

pub fn default_injector() -> impl InputInjector {
    StubInjector
}

#[derive(Clone, Debug)]
pub struct StubInjector;

impl InputInjector for StubInjector {
    fn inject(&mut self, _event: &InputEvent) -> Result<()> {
        Ok(())
    }
}
