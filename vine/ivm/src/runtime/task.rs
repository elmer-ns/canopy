use crate::runtime::port::Port;

pub struct Task<'ivm> {
  /// Active pairs that should be "fast" to process (generally, those which do
  /// not allocate memory).
  pub(crate) active_fast: Vec<(Port<'ivm>, Port<'ivm>)>,
  /// Active pairs that may be "slow" to process (generally, those which may
  /// allocate memory).
  pub(crate) active_slow: Vec<(Port<'ivm>, Port<'ivm>)>,
}

impl<'ivm> Task<'ivm> {
  pub fn new() -> Self {
    Self { active_fast: Vec::new(), active_slow: Vec::new() }
  }
}
