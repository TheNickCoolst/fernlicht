//! Plays the host's sound.

use std::sync::{Arc, Mutex, MutexGuard};

use sr_audio::{AudioReceiver, PcmQueue, Speaker};

type Receiver = Arc<Mutex<AudioReceiver>>;

fn lock(receiver: &Receiver) -> MutexGuard<'_, AudioReceiver> {
    receiver.lock().unwrap_or_else(|e| e.into_inner())
}

/// Decoder and output device. A missing device only means silence.
pub struct Sound {
    queue: PcmQueue,
    receiver: Option<Receiver>,
    speaker: Option<Speaker>,
}

impl Sound {
    /// Open the default output device; with `muted` only decode.
    pub fn new(muted: bool) -> Sound {
        let queue = PcmQueue::default();
        let receiver = AudioReceiver::new(queue.clone())
            .map_err(|e| log::warn!("no sound: {e}"))
            .ok()
            .map(|receiver| Arc::new(Mutex::new(receiver)));
        let speaker = if muted {
            None
        } else {
            Speaker::open(queue.clone())
                .map_err(|e| log::warn!("no sound: {e}"))
                .ok()
        };
        Sound {
            queue,
            receiver,
            speaker,
        }
    }

    /// What takes in the packets from the host, on whatever thread they come.
    pub fn listener(&self) -> impl FnMut(u32, &[u8]) + Send + 'static {
        let receiver = self.receiver.clone();
        move |seq, data| {
            if let Some(receiver) = &receiver {
                lock(receiver).packet(seq, data);
            }
        }
    }

    /// Open the device again if it is gone. Call now and then.
    pub fn check(&mut self) {
        if let Some(speaker) = &mut self.speaker {
            speaker.check();
        }
    }

    /// How many packets never came and were made up for.
    pub fn concealed(&self) -> u32 {
        self.receiver
            .as_ref()
            .map_or(0, |receiver| lock(receiver).concealed())
    }

    /// The samples waiting to be played.
    pub fn queue(&self) -> PcmQueue {
        self.queue.clone()
    }

    /// Loudest sample since the last call.
    pub fn take_peak(&self) -> u16 {
        self.queue.take_peak()
    }
}
