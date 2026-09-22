use ivy::name::NameId;

use crate::{
  host::ext::ExtTyRegister,
  program::Program,
  runtime::{ext::ExtTyCastStatic, graft::Graft, word::Word},
};

/// An immutable, reusable reference to a program.
///
/// The referenced program is owned by the IVM's program arena and remains valid
/// for the entire `'ivm` lifetime.
#[derive(Clone, Copy)]
pub struct ProgramHandle<'ivm> {
  program: &'ivm Program<'ivm>,
}

// SAFETY:
// These are safe, since [ProgramHandle] can only produce immutable references
// to a Graft
unsafe impl<'ivm> Send for ProgramHandle<'ivm> {}
unsafe impl<'ivm> Sync for ProgramHandle<'ivm> {}

impl<'ivm> ExtTyCastStatic<'ivm> for ProgramHandle<'ivm> {
  const COPY: bool = true;

  fn into_payload_static(value: Self) -> crate::runtime::word::Word {
    let ptr = value.program as *const Program<'ivm> as *const ();
    Word::from_ptr(ptr)
  }

  unsafe fn from_payload_static(payload: crate::runtime::word::Word) -> Self {
    let ptr = payload.ptr() as *const Program<'ivm>;

    Self { program: unsafe { &*ptr } }
  }
}

impl<'ivm> ExtTyRegister<'ivm> for ProgramHandle<'ivm> {
  type With<'x> = ProgramHandle<'x>;
}

impl<'ivm> ProgramHandle<'ivm> {
  pub fn new(program: &'ivm Program<'ivm>) -> Self {
    Self { program }
  }

  pub fn graft(&self, name: NameId) -> Option<GraftHandle<'ivm>> {
    self.program.graft(name).map(|graft| GraftHandle { graft })
  }
}

/// An immutable, reusable reference to a graft.
///
/// The referenced graft is owned by the IVM's graft arena and remains valid
/// for the entire `'ivm` lifetime
pub struct GraftHandle<'ivm> {
  graft: &'ivm Graft<'ivm>,
}

impl<'ivm> GraftHandle<'ivm> {
  pub fn new(graft: &'ivm Graft<'ivm>) -> Self {
    Self { graft }
  }

  pub fn graft(&self) -> &'ivm Graft<'ivm> {
    self.graft
  }
}

impl<'ivm> ExtTyCastStatic<'ivm> for GraftHandle<'ivm> {
  const COPY: bool = true;

  fn into_payload_static(value: Self) -> crate::runtime::word::Word {
    let ptr = value.graft as *const Graft<'ivm> as *const ();
    Word::from_ptr(ptr)
  }

  unsafe fn from_payload_static(payload: crate::runtime::word::Word) -> Self {
    let ptr = payload.ptr() as *const Graft<'ivm>;

    Self { graft: unsafe { &*ptr } }
  }
}

impl<'ivm> ExtTyRegister<'ivm> for GraftHandle<'ivm> {
  type With<'x> = GraftHandle<'x>;
}
