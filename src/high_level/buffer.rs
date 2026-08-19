//! Decodes mp3 frames, and handles wrapping around the ring buffer
//! to ensure frames are contiguous
use crate::prelude::*;

pub struct Reader<'a, const RESERVE: usize, const SIZE: usize> {
    pub buffer: CircularBufferConsumer<'a, SIZE>,
    pub tmp: &'a mut [u8; RESERVE],
    pub tmp_start: Option<usize>,
    pub decoder: &'a mut Decoder,
}

#[derive(Debug, defmt::Format)]
pub enum Error {
    Decoding,
    GrantNotAvailable,
    Roll,
}

impl<'a, const RESERVE: usize, const SIZE: usize> Reader<'a, RESERVE, SIZE> {
    /// it must be awaited with a timeout, as it may never complete if the buffer is not filled
    pub async fn wait_for_half_full(&mut self) {
        loop {
            let amount = {
                self.buffer
                    .split_read()
                    .map(|x| x.combined_len())
                    .unwrap_or(0)
            };
            if amount >= SIZE / 2 {
                break;
            }
            embassy_time::Timer::after(embassy_time::Duration::from_millis(1)).await;
        }
    }
    pub async fn flush(&mut self) {
        while let Ok(grant) = self.buffer.split_read() {
            let len = grant.combined_len();
            grant.release(len);
        }
    }
    pub fn size(&mut self) -> usize {
        self.buffer
            .split_read()
            .map(|x| x.combined_len())
            .unwrap_or(0)
    }
    pub async fn audio_decode(&mut self, pcm: &mut [f32]) -> Result<FrameInfo, Error> {
        let Ok(read_grant) = self.buffer.split_read() else {
            return Err(Error::GrantNotAvailable);
        };
        let (first, second) = read_grant.bufs();
        let total_available = first.len() + second.len();

        // If we don't have enough data at all, wait for more
        if total_available < 512 {
            read_grant.release(0);
            Timer::after_millis(1).await;
            return Err(Error::GrantNotAvailable);
        }

        if first.len() > RESERVE / 2 {
            self.tmp_start = None;
            let (used, frame) = self.decoder.decode(first, pcm);
            read_grant.release(used);
            if let Some(frame) = frame {
                return Ok(frame);
            }
            Err(Error::Decoding)
        } else {
            // Check if tmp_start is still valid (first.len() must be <= tmp_start)
            // If not valid, reset and try again
            if let Some(ts) = self.tmp_start {
                if first.len() > ts {
                    // Buffer state changed, reset tmp_start
                    self.tmp_start = None;
                }
            }

            if self.tmp_start.is_none() {
                if second.len() < RESERVE - first.len() {
                    // not enough data to roll - wait for more data

                    error!("Not enough data to roll {} {}", first.len(), second.len());
                    read_grant.release(0);
                    Timer::after_micros(100).await;
                    return Err(Error::Roll);
                }
                self.tmp_start = Some(first.len());
                // try joining buffers
                self.tmp[..first.len()].copy_from_slice(first);
                self.tmp[first.len()..].copy_from_slice(&second[..(RESERVE - first.len())]);
            }

            let tmp_start = self.tmp_start.unwrap();
            let offset = tmp_start.saturating_sub(first.len());
            let (used, frame) = self.decoder.decode(&self.tmp[offset..], pcm);
            read_grant.release(used);
            if let Some(frame) = frame {
                Ok(frame)
            } else {
                // Reset tmp state on decode failure
                self.tmp_start = None;
                Err(Error::Roll)
            }
        }
    }
}
