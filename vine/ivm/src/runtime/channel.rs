use std::collections::VecDeque;

use crate::{
  host::ext::ExtTyRegister,
  runtime::{
    ext::{ExtTyCastStatic, ExtVal},
    word::Word,
  },
};

pub struct ChannelReceiver(pub ChannelId);
pub struct ChannelSender(pub ChannelId);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelId(pub(crate) usize);

pub struct Channel<'ivm> {
  pub(crate) receiver: bool,
  pub(crate) sender_count: usize,

  queue: VecDeque<ExtVal<'ivm>>,
}

impl<'ivm> Channel<'ivm> {
  pub fn send(&mut self, value: ExtVal<'ivm>) {
    self.queue.push_back(value);
  }

  pub fn recv(&mut self) -> Option<ExtVal<'ivm>> {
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

  pub fn create_channel(&mut self) -> (ChannelSender, ChannelReceiver) {
    let channel = Channel { queue: VecDeque::new(), receiver: true, sender_count: 1 };
    let index = self.0.len();
    self.0.push(channel);

    let id = ChannelId(index);
    let sender = ChannelSender(id);
    let receiver = ChannelReceiver(id);

    (sender, receiver)
  }

  pub fn get_channel(&self, id: ChannelId) -> Option<&Channel<'ivm>> {
    self.0.get(id.0)
  }

  pub fn get_channel_mut(&mut self, id: ChannelId) -> Option<&mut Channel<'ivm>> {
    self.0.get_mut(id.0)
  }
}

impl ExtTyCastStatic<'_> for ChannelId {
  const COPY: bool = true;

  fn into_payload_static(ChannelId(id): Self) -> super::word::Word {
    Word::from_bits((id as u64) << 3)
  }

  unsafe fn from_payload_static(payload: super::word::Word) -> Self {
    let id = (payload.bits() >> 3) as usize;
    ChannelId(id)
  }
}

impl ExtTyRegister<'_> for ChannelId {
  type With<'x> = Self;
}

impl ExtTyCastStatic<'_> for ChannelReceiver {
  const COPY: bool = false;

  fn into_payload_static(Self(id): Self) -> super::word::Word {
    ChannelId::into_payload_static(id)
  }

  unsafe fn from_payload_static(payload: super::word::Word) -> Self {
    let id = unsafe { ChannelId::from_payload_static(payload) };
    Self(id)
  }
}

impl ExtTyRegister<'_> for ChannelReceiver {
  type With<'x> = Self;
}

impl ExtTyCastStatic<'_> for ChannelSender {
  const COPY: bool = true;

  fn into_payload_static(Self(id): Self) -> super::word::Word {
    ChannelId::into_payload_static(id)
  }

  unsafe fn from_payload_static(payload: super::word::Word) -> Self {
    let id = unsafe { ChannelId::from_payload_static(payload) };
    Self(id)
  }
}

impl ExtTyRegister<'_> for ChannelSender {
  type With<'x> = Self;
}
