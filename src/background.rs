#![forbid(unsafe_code)]

use crate::AppWindow;
use image::{AnimationDecoder, codecs::gif::GifDecoder};
use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer};
use std::{
    io::Cursor,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

enum Signal {
    Presented,
    Stop,
}
pub struct Playback(mpsc::Sender<Signal>);

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.0.send(Signal::Stop);
    }
}

pub fn attach(window: &AppWindow) -> Playback {
    let weak = window.as_weak();
    let (sender, receiver) = mpsc::channel();
    let ack = sender.clone();
    thread::spawn(move || {
        let mut deadline = Instant::now();
        loop {
            let Ok(gif) = GifDecoder::new(Cursor::new(
                include_bytes!("../assets/background.gif").as_slice(),
            )) else {
                return;
            };
            for frame in gif.into_frames() {
                let Ok(frame) = frame else { return };
                let (ms, divisor) = frame.delay().numer_denom_ms();
                let delay = Duration::from_millis(u64::from((ms / divisor).max(1)));
                let image = frame.into_buffer();
                let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    image.as_raw(),
                    image.width(),
                    image.height(),
                );
                // Decode during the preceding frame's display interval.
                if !matches!(
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    return;
                }
                let ack = ack.clone();
                if weak
                    .upgrade_in_event_loop(move |window| {
                        window.set_background_frame(slint::Image::from_rgba8(pixels));
                        let _ = ack.send(Signal::Presented);
                    })
                    .is_err()
                {
                    return;
                }
                if !matches!(receiver.recv(), Ok(Signal::Presented)) {
                    return;
                }
                deadline = (deadline + delay).max(Instant::now());
            }
        }
    });
    Playback(sender)
}
