//! Puts frames into the order in which they are shown.

use std::collections::VecDeque;

use crate::frame::Frame;

/// Frames on their way out.
///
/// All formats here have the same simple rule. A frame that others can be
/// predicted from is shown after all the B frames that follow it in the stream.
#[derive(Debug, Default)]
pub(crate) struct Output {
    waiting: Option<Frame>,
    ready: VecDeque<Frame>,
    /// Whether timestamps are in the order of the packets, and not in that of the frames.
    pub has_decoding_times: bool,
}

impl Output {
    /// Takes a frame that is shown before the one that waits, or video without
    /// any B frames.
    pub fn show(&mut self, mut frame: Frame) {
        if let (true, Some(waiting)) = (self.has_decoding_times, &mut self.waiting)
            && let (Some(own), Some(other)) =
                (&mut frame.info.timestamp, &mut waiting.info.timestamp)
        {
            // It takes the earlier one, and the frame that waits ends up with the last.
            std::mem::swap(own, other);
        }
        self.ready.push_back(frame);
    }

    /// Takes a frame that B frames can be shown before.
    pub fn show_later(&mut self, frame: Frame) {
        self.ready.extend(self.waiting.replace(frame));
    }

    /// Lets the last frame go.
    pub fn finish(&mut self) {
        self.ready.extend(self.waiting.take());
    }

    pub fn next(&mut self) -> Option<Frame> {
        self.ready.pop_front()
    }

    pub fn clear(&mut self) {
        self.waiting = None;
        self.ready.clear();
    }
}
