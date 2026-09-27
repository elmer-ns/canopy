use crate::{
  host::ext::ExtTyRegister,
  runtime::{ext::ExtTyCastStatic, port::Port, word::Word},
};

#[derive(Default)]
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

#[derive(Default)]
pub struct Tasks<'ivm>(Vec<Task<'ivm>>);

impl<'ivm> Tasks<'ivm> {
  pub fn task(&self, id: TaskId) -> Option<&Task<'ivm>> {
    self.0.get(id.0)
  }

  pub fn task_mut(&mut self, id: TaskId) -> &mut Task<'ivm> {
    if id.0 >= self.0.len() {
      self.0.resize_with(id.0 + 1, Default::default);
    }

    self.0.get_mut(id.0).unwrap()
  }
}

#[derive(Debug, Clone, Copy)]
pub struct TaskId(usize);

impl TaskId {
  pub const MAIN: Self = Self(0);
}

#[derive(Debug, Clone, Copy)]
pub struct TaskToken {
  pub id: TaskId,
}

impl<'ivm> ExtTyCastStatic<'ivm> for TaskToken {
  const COPY: bool = false;

  fn into_payload_static(value: Self) -> super::word::Word {
    Word::from_bits((value.id.0 >> 3) as u64)
  }

  unsafe fn from_payload_static(payload: super::word::Word) -> Self {
    Self { id: TaskId((payload.bits() as usize) << 3) }
  }
}

impl ExtTyRegister<'_> for TaskToken {
  type With<'x> = TaskToken;
}

pub trait TaskHandler {
  fn new_task(&mut self) -> TaskId;
}

pub struct SingleThreadedTaskHandler {
  task_count: usize,
}

impl SingleThreadedTaskHandler {
  pub fn new(task_count: usize) -> Self {
    Self { task_count }
  }
}

impl TaskHandler for SingleThreadedTaskHandler {
  fn new_task(&mut self) -> TaskId {
    let index = self.task_count;

    self.task_count += 1;

    TaskId(index)
  }
}
