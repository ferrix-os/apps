//! The network driver's channel, and whether anything can be waiting in it.
use super::Wire;
use ferrix_native_abi::signals::Signals;
use ferrix_netring::batch::Batch;
use ferrix_rt::Kernel;
use ferrix_rt::native::{channel::ReadError, error::Error, handle::Object, port::Port};

/// The key of the port's packets that say a frame may have come.
pub const KEY: u64 = 1;

pub struct Link {
    pub channel: Wire,
    /// The port has not said that anything came since it was last asked to.
    armed: bool,
}

/// What [`Link::receive`] found.
pub enum Received {
    /// Frames, in the batch.
    Frames,
    /// How many the driver has dropped so far.
    Dropped(u64),
    Nothing,
}

impl Link {
    pub const fn new(channel: Wire) -> Self {
        Self {
            channel,
            armed: false,
        }
    }

    /// Whether [`Link::receive`] can find nothing: the port would have said.
    pub const fn quiet(&self) -> bool {
        self.armed
    }

    pub fn receive(&self, frames: &mut Batch) -> Result<Received, i32> {
        match self.channel.read(frames.buffer(), &mut []) {
            Ok(data) if data.bytes == 8 => Ok(Received::Dropped(frames.counter())),
            Ok(data) if frames.decode(data.bytes) => Ok(Received::Frames),
            Err(ReadError::Failed(Error::ShouldWait)) => Ok(Received::Nothing),
            _ => Err(19),
        }
    }

    pub fn send(&self, frames: &Batch) -> Result<(), Error> {
        self.channel.write(frames.bytes())
    }

    /// Have `port` say when a frame comes; false if it cannot. After this and
    /// until [`Link::woken`], [`Link::quiet`] holds.
    pub fn arm(&mut self, port: &Port<Kernel>) -> bool {
        self.armed = self.armed
            || self
                .channel
                .wait_async(port, Signals::READABLE | Signals::PEER_CLOSED, KEY)
                .is_ok();
        self.armed
    }

    /// The port said [`KEY`], or is not used any more: look without being told.
    pub const fn woken(&mut self) {
        self.armed = false;
    }
}
