use std::ops::{Deref, DerefMut};

use crate::command::FluentCommand;

#[derive(Clone, Debug)]
pub struct OuchBinary(FluentCommand);

impl OuchBinary {
    pub fn find() -> Option<OuchBinary> {
        FluentCommand::find("ouch").map(OuchBinary)
    }
}

impl Deref for OuchBinary {
    type Target = FluentCommand;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for OuchBinary {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
