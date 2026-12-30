//! What of the storage was agreed on before the device left its system,
//! and whether the storage the install system then reads is that storage.
//! An agreement never erases anything by itself: it is held against the
//! layout read, and where it doesn't hold the person is asked again.
use crate::{DeviceId, Layout};

/// What was agreed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Agreed {
    /// The system goes beside the device's own, where that erases nothing.
    Beside,
    /// The place the storage showed for it ([`Layout::goes`]), with what
    /// that erases.
    As(Place),
    /// The device's own system goes, with everything named.
    Whole(Whole),
}

/// A place for the system on a storage that was read: what the install
/// erases there, the device's own system beside it, and the bytes it gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The partitions it erases: name and whole GB.
    pub erased: Vec<(String, u32)>,
    /// The device's own system, which stays, in whole GB.
    pub ipados_gb: u32,
    /// What the system's own partition gets.
    pub bytes: u64,
}

/// Everything that goes when the device's own system is erased, as the
/// person was told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Whole {
    /// The device's own system in whole GB, where the storage was read;
    /// None: it was named without a size.
    pub ipados_gb: Option<u32>,
    /// Every partition after it that was named: name and whole GB. Where
    /// the storage wasn't read, none was.
    pub outside: Vec<(String, u32)>,
}

/// An agreement and the device it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agreement {
    pub device: DeviceId,
    pub agreed: Agreed,
}

impl Agreed {
    /// The place `layout` shows for the system, to agree on; None where it
    /// names none.
    pub fn place(layout: &Layout) -> Option<Agreed> {
        let _ = layout;
        None
    }

    /// Erasing the device's own system, as named from `layout` (the
    /// storage read while a Linux of ours runs), or without one.
    pub fn whole(layout: Option<&Layout>) -> Agreed {
        let _ = layout;
        Agreed::Whole(Whole { ipados_gb: None, outside: Vec::new() })
    }

    /// Whether `layout`, as the install system read it, is what was agreed
    /// on: the same things erased, each within a GB of its size, and
    /// nothing nobody named.
    pub fn holds(&self, layout: &Layout) -> bool {
        let _ = layout;
        false
    }
}
