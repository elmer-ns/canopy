use std::{collections::VecDeque, debug_assert};

use crate::runtime::ext::{ExtTyId, ExtVal};

pub struct ChannelId(usize);

pub struct Channel<'ivm> {
  ty: ExtTyId<'ivm>,
  queue: VecDeque<ExtVal<'ivm>>,
}

impl<'ivm> Channel<'ivm> {
  pub fn ty(&self) -> &ExtTyId<'ivm> {
    &self.ty
  }

  pub fn push(&mut self, value: ExtVal<'ivm>) {
    debug_assert!(value.ty_id() == self.ty);

    self.queue.push_back(value);
  }

  pub fn pop(&mut self) -> Option<ExtVal<'ivm>> {
    self.queue.pop_front()
  }

  pub fn len(&self) -> usize {
    self.queue.len()
  }
}

pub struct Channels<'ivm>(Vec<Channel<'ivm>>);

impl<'ivm> Channels<'ivm> {
  pub fn new() -> Self {
    Self(Vec::new())
  }

  pub fn create_channel(&mut self, ty: ExtTyId<'ivm>) -> ChannelId {
    let channel = Channel { ty, queue: VecDeque::new() };
    let index = self.0.len();
    self.0.push(channel);
    ChannelId(index)
  }

  pub fn get_channel(&self, id: ChannelId) -> Option<&Channel<'ivm>> {
    self.0.get(id.0)
  }

  pub fn get_channel_mut(&mut self, id: ChannelId) -> Option<&mut Channel<'ivm>> {
    self.0.get_mut(id.0)
  }
}
