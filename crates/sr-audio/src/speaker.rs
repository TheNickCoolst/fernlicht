//! Plays a [`PcmQueue`] on the default output device.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sr_core::Result;

use crate::pcm::PcmQueue;

/// Pause between attempts to open the device again.
const REOPEN_DELAY: Duration = Duration::from_secs(1);

/// The open output device.
pub struct Speaker {
    queue: PcmQueue,
    failed: Arc<AtomicBool>,
    stream: Option<imp::Stream>,
    opened: Instant,
}

impl Speaker {
    /// Open the default device. Playback begins once the queue has a reserve.
    pub fn open(queue: PcmQueue) -> Result<Speaker> {
        let failed = Arc::new(AtomicBool::new(false));
        let stream = imp::Stream::open(queue.clone(), Arc::clone(&failed))?;
        Ok(Speaker {
            queue,
            failed,
            stream: Some(stream),
            opened: Instant::now(),
        })
    }

    /// Open the device again after it failed, for example because headphones
    /// were unplugged. Call now and then.
    pub fn check(&mut self) {
        let broken = self.stream.is_none() || self.failed.load(Ordering::Acquire);
        if !broken || self.opened.elapsed() < REOPEN_DELAY {
            return;
        }
        self.stream = None;
        self.opened = Instant::now();
        self.failed.store(false, Ordering::Release);
        match imp::Stream::open(self.queue.clone(), Arc::clone(&self.failed)) {
            Ok(stream) => self.stream = Some(stream),
            Err(e) => log::warn!("sound output: {e}"),
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use sr_core::Error;

    pub struct Stream(#[allow(dead_code)] cpal::Stream);

    /// Frames the device takes at a time, 5 ms. Twice that is usual.
    const BUFFER: u32 = 256;

    impl Stream {
        pub fn open(queue: PcmQueue, failed: Arc<AtomicBool>) -> Result<Stream> {
            let open = |size| Stream::open_with(size, queue.clone(), Arc::clone(&failed));
            open(cpal::BufferSize::Fixed(BUFFER)).or_else(|e| {
                log::debug!("sound output with a short buffer: {e}");
                open(cpal::BufferSize::Default)
            })
        }

        fn open_with(
            buffer_size: cpal::BufferSize,
            queue: PcmQueue,
            failed: Arc<AtomicBool>,
        ) -> Result<Stream> {
            let platform = |e: cpal::Error| Error::platform(e.to_string());
            let device = cpal::default_host()
                .default_output_device()
                .ok_or_else(|| Error::platform("no output device"))?;
            let config = cpal::StreamConfig {
                channels: 2,
                sample_rate: sr_core::AUDIO_SAMPLE_RATE,
                buffer_size,
            };
            let mut pcm = Vec::new();
            let stream = device
                .build_output_stream(
                    config,
                    move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                        pcm.resize(out.len(), 0i16);
                        queue.fill(&mut pcm);
                        for (slot, v) in out.iter_mut().zip(&pcm) {
                            *slot = f32::from(*v) / 32768.0;
                        }
                    },
                    move |e| {
                        if crate::keeps_running(&e) {
                            return log::debug!("sound output: {e}");
                        }
                        log::warn!("sound output: {e}");
                        failed.store(true, Ordering::Release);
                    },
                    None,
                )
                .map_err(platform)?;
            stream.play().map_err(platform)?;
            Ok(Stream(stream))
        }
    }
}

/// AAudio, the system's low-latency output since Android 8.
#[cfg(target_os = "android")]
mod imp {
    use super::*;
    use sr_core::Error;
    use std::ffi::c_void;
    use std::sync::atomic::AtomicI32;

    const OK: i32 = 0;
    const FORMAT_PCM_I16: i32 = 1;
    const PERFORMANCE_LOW_LATENCY: i32 = 12;
    const CALLBACK_CONTINUE: i32 = 0;

    type DataCallback = extern "C" fn(*mut c_void, *mut c_void, *mut c_void, i32) -> i32;
    type ErrorCallback = extern "C" fn(*mut c_void, *mut c_void, i32);

    #[link(name = "aaudio")]
    extern "C" {
        fn AAudio_createStreamBuilder(builder: *mut *mut c_void) -> i32;
        fn AAudioStreamBuilder_setSampleRate(builder: *mut c_void, rate: i32);
        fn AAudioStreamBuilder_setChannelCount(builder: *mut c_void, count: i32);
        fn AAudioStreamBuilder_setFormat(builder: *mut c_void, format: i32);
        fn AAudioStreamBuilder_setPerformanceMode(builder: *mut c_void, mode: i32);
        fn AAudioStreamBuilder_setDataCallback(
            builder: *mut c_void,
            callback: DataCallback,
            user: *mut c_void,
        );
        fn AAudioStreamBuilder_setErrorCallback(
            builder: *mut c_void,
            callback: ErrorCallback,
            user: *mut c_void,
        );
        fn AAudioStreamBuilder_openStream(builder: *mut c_void, stream: *mut *mut c_void) -> i32;
        fn AAudioStreamBuilder_delete(builder: *mut c_void) -> i32;
        fn AAudioStream_requestStart(stream: *mut c_void) -> i32;
        fn AAudioStream_close(stream: *mut c_void) -> i32;
        fn AAudioStream_getFramesPerBurst(stream: *mut c_void) -> i32;
        fn AAudioStream_getBufferSizeInFrames(stream: *mut c_void) -> i32;
        fn AAudioStream_setBufferSizeInFrames(stream: *mut c_void, frames: i32) -> i32;
        fn AAudioStream_getXRunCount(stream: *mut c_void) -> i32;
    }

    struct Context {
        queue: PcmQueue,
        failed: Arc<AtomicBool>,
        /// Dropouts so far.
        xruns: AtomicI32,
    }

    pub struct Stream {
        stream: *mut c_void,
        context: *mut Context,
    }

    // SAFETY: AAudio streams may be closed from any thread, and the context is
    // only shared through its own locks.
    unsafe impl Send for Stream {}

    extern "C" fn on_data(
        stream: *mut c_void,
        user: *mut c_void,
        data: *mut c_void,
        n: i32,
    ) -> i32 {
        // SAFETY: `user` is the Context, freed only after the stream is closed;
        // `data` holds `n` stereo frames of i16, the format requested below.
        unsafe {
            let context = &*user.cast::<Context>();
            let out = std::slice::from_raw_parts_mut(data.cast::<i16>(), n.max(0) as usize * 2);
            context.queue.fill(out);
            // Every dropout makes the device's buffer a little longer.
            let xruns = AAudioStream_getXRunCount(stream);
            if xruns > context.xruns.swap(xruns, Ordering::Relaxed) {
                let size = AAudioStream_getBufferSizeInFrames(stream);
                let burst = AAudioStream_getFramesPerBurst(stream);
                AAudioStream_setBufferSizeInFrames(stream, size + burst);
            }
        }
        CALLBACK_CONTINUE
    }

    extern "C" fn on_error(_: *mut c_void, user: *mut c_void, _: i32) {
        // SAFETY: see `on_data`.
        unsafe { &*user.cast::<Context>() }
            .failed
            .store(true, Ordering::Release);
    }

    fn check(code: i32) -> Result<()> {
        if code == OK {
            Ok(())
        } else {
            Err(Error::platform(format!("AAudio error {code}")))
        }
    }

    impl Stream {
        pub fn open(queue: PcmQueue, failed: Arc<AtomicBool>) -> Result<Stream> {
            let mut builder = std::ptr::null_mut();
            // SAFETY: plain C calls; the builder is deleted on every path, the
            // context outlives the stream (see `drop`).
            unsafe {
                check(AAudio_createStreamBuilder(&mut builder))?;
                let context = Box::into_raw(Box::new(Context {
                    queue,
                    failed,
                    xruns: AtomicI32::new(0),
                }));
                AAudioStreamBuilder_setSampleRate(builder, sr_core::AUDIO_SAMPLE_RATE as i32);
                AAudioStreamBuilder_setChannelCount(builder, 2);
                AAudioStreamBuilder_setFormat(builder, FORMAT_PCM_I16);
                AAudioStreamBuilder_setPerformanceMode(builder, PERFORMANCE_LOW_LATENCY);
                AAudioStreamBuilder_setDataCallback(builder, on_data, context.cast());
                AAudioStreamBuilder_setErrorCallback(builder, on_error, context.cast());
                let mut stream = std::ptr::null_mut();
                let opened = check(AAudioStreamBuilder_openStream(builder, &mut stream));
                AAudioStreamBuilder_delete(builder);
                if let Err(e) = opened {
                    drop(Box::from_raw(context));
                    return Err(e);
                }
                let stream = Stream { stream, context };
                // As short as the device allows, see `on_data`.
                let burst = AAudioStream_getFramesPerBurst(stream.stream);
                AAudioStream_setBufferSizeInFrames(stream.stream, 2 * burst);
                check(AAudioStream_requestStart(stream.stream))?;
                Ok(stream)
            }
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: closing ends the callbacks, after that nobody uses the
            // context any more.
            unsafe {
                AAudioStream_close(self.stream);
                drop(Box::from_raw(self.context));
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "android")))]
mod imp {
    use super::*;

    pub struct Stream;

    impl Stream {
        pub fn open(_: PcmQueue, _: Arc<AtomicBool>) -> Result<Stream> {
            Err(sr_core::Error::unsupported("sound output on this system"))
        }
    }
}
