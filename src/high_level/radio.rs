#[cfg(feature = "shift_levels")]
use crate::high_level::speed_shifter::FrequencyState;
use crate::prelude::*;
trait FromF32 {
    fn as_integer(x: f32) -> Self;
}
impl FromF32 for i16 {
    #[inline(always)]
    fn as_integer(x: f32) -> Self {
        x as i16
    }
}
impl FromF32 for i32 {
    #[inline(always)]
    fn as_integer(x: f32) -> Self {
        x as i32
    }
}

#[inline(always)]
fn light_round<T: FromF32>(val: f32) -> T {
    if val >= 0.0 {
        T::as_integer(val + 0.5)
    } else {
        T::as_integer(val - 0.5)
    }
}
pub trait I2SDataType: Copy + Default {
    const DATA_TYPE: DataFormat;
    fn from_float(f: f32, volume: u8) -> Self;
}
impl I2SDataType for i16 {
    const DATA_TYPE: DataFormat = DataFormat::Data16Channel16;
    #[inline(always)]
    fn from_float(f: f32, volume: u8) -> Self {
        let multiplier = ((1 << (Self::DATA_TYPE.data_bits() - 1 - volume)) - 1) as f32;
        /*if f >= 1.0 || f <= -1.0 {
            warn!("clamping audio sample: {}", f);
        }*/
        let clamped = f.clamp(-1.0, 1.0);

        light_round(clamped * multiplier)
    }
}
impl I2SDataType for i32 {
    const DATA_TYPE: DataFormat = DataFormat::Data32Channel32;
    #[inline(always)]
    fn from_float(f: f32, volume: u8) -> Self {
        let multiplier = ((1 << (Self::DATA_TYPE.data_bits() - 1 - volume)) - 1) as f32;
        if f >= 1.0 || f <= -1.0 {
            warn!("clamping audio sample: {}", f);
        }
        let clamped = f.clamp(-1.0, 1.0);
        light_round(clamped * multiplier)
    }
}

#[derive(defmt::Format, Debug, Clone)]
pub struct StreamInfo {
    pub sample_rate: u32,
    pub channels: u8,
    pub bit_rate: u32,
}
impl Default for StreamInfo {
    fn default() -> Self {
        Self {
            sample_rate: 44100,
            channels: 2,
            bit_rate: 192,
        }
    }
}

pub fn i2s_init<DataType: I2SDataType>(
    i2s0: I2S0<'static>,
    dma_i2s0: DMA_I2S0<'static>,
    out: AnyPin<'static>,
    ws: AnyPin<'static>,
    sck: AnyPin<'static>,
    info: StreamInfo,
) -> (
    I2sTx<'static, Async>,
    &'static mut [u8; MAX_SAMPLES_PER_FRAME * 2 * 4],
) {
    let (tx_buffer, tx_descriptors, _, _) =
        dma_buffers!(MAX_SAMPLES_PER_FRAME * size_of::<u16>() * 4, 0);
    let config = I2sConfig::new_tdm_philips()
        .with_sample_rate(Rate::from_hz(info.sample_rate))
        .with_data_format(DataType::DATA_TYPE)
        .with_channels(Channels::STEREO);

    let tx_builder = I2s::new(i2s0, dma_i2s0, config)
        .unwrap()
        //.with_mclk(mclk)
        .into_async()
        .i2s_tx;
    let tx = tx_builder
        .with_dout(out)
        .with_ws(ws)
        .with_bclk(sck)
        .build(tx_descriptors);

    (tx, tx_buffer)
}

pub async fn run_webradio<
    const SIZE: usize,
    DataType: I2SDataType,
    const AUDIO_ROLL_BUFF_SIZE: usize,
>(
    i2s0: I2S0<'static>,
    dma_i2s0: DMA_I2S0<'static>,
    out: AnyPin<'static>,
    ws: AnyPin<'static>,
    sck: AnyPin<'static>,
    reader: CircularBufferConsumer<'static, SIZE>,
    volume_decrease: u8,
) -> ! {
    info!("Starting webradio task...");

    let mut reserve_buffer = [0; AUDIO_ROLL_BUFF_SIZE];

    let mut pcm = [0.0; MAX_SAMPLES_PER_FRAME];
    let mut pcm_out = [DataType::default(); MAX_SAMPLES_PER_FRAME];
    let mut decoder = Decoder::new();
    let mut buffer_reader = Reader::<AUDIO_ROLL_BUFF_SIZE, SIZE> {
        buffer: reader,
        tmp: &mut reserve_buffer,
        tmp_start: None,
        decoder: &mut decoder,
    };

    with_timeout(Duration::from_secs(30), buffer_reader.wait_for_half_full()).await.unwrap();
    let r = loop {
        let x = buffer_reader.audio_decode(&mut pcm).await;
        match x {
            Ok(frame) => break frame,
            Err(e) => {
                if buffer_reader.size() < 512 {
                    panic!("invalid data in buffer, not enough to decode first frame");
                }
                warn!("Error decoding initial MP3 frame: {:?}", e);
                Timer::after_millis(1).await;
            }
        }
    };
    let stream_info = StreamInfo {
        sample_rate: r.sample_rate as u32,
        channels: r.channels as u8,
        bit_rate: r.bitrate as u32,
    };
    let (mut tx, tx_buffer) =
        i2s_init::<DataType>(i2s0, dma_i2s0, out, ws, sck, stream_info.clone());

    let mut audio_sender = tx.write_dma_circular(tx_buffer).unwrap();
    let start = Instant::now();
    let mut decoded = 0;

    let mut error_count = 0;
    let time_from_start = Instant::now().as_millis();
    info!(
        "Starting audio playback: {}Hz, {} channels, {}kbps at {}ms",
        stream_info.sample_rate, stream_info.channels, stream_info.bit_rate, time_from_start
    );
    #[cfg(feature = "shift_levels")]
    let mut frequency_state = FrequencyState::Good;

    loop {
        let frame = match buffer_reader.audio_decode(&mut pcm).await {
            Ok(frame) => frame,
            Err(e) => {
                error_count += 1;
                error!("Error decoding MP3 frame: {:?}", e);
                // After many consecutive errors, wait for buffer to fill again
                // This handles reconnection scenarios where the buffer starves
                if error_count > 10000 {
                    panic!("Too many decoding errors, stopping playback.");
                }
                Timer::after_millis(1).await;

                continue;
            }
        };
        error_count = 0; // Reset on successful decode

        //IO THINGS
        decoded += 1;
        if decoded % 200 == 0 {
            let buffer = buffer_reader
                .buffer
                .split_read()
                .map(|x| x.combined_len())
                .unwrap_or(0);
            #[cfg(feature = "shift_levels")]
            {
                if buffer < (SIZE * 6)/8 {
                    frequency_state.update(FrequencyState::TooLow, frame.sample_rate);
                } else if buffer > (SIZE * 7)/8{
                    frequency_state.update(FrequencyState::TooHigh, frame.sample_rate);
                } else {
                    frequency_state.update(FrequencyState::Good, frame.sample_rate);
                }
            }
            let late = (decoded as i64 * frame.samples_produced as i64 * 1000)
                / frame.sample_rate as i64
                - start.elapsed().as_millis() as i64;

            /*if late < -1000 {
                panic!("too late");
            }*/
            info!(
                "decoded:{} elapsed:{} {}ksamples/s late {}ms, bytes in buff: {}",
                decoded,
                start.elapsed().as_millis(),
                decoded as f32 * frame.samples_produced as f32 / start.elapsed().as_millis() as f32,
                late,
                buffer
            );
        }

        pcm_out.iter_mut().zip(pcm.iter()).for_each(|(out, inp)| {
            *out = DataType::from_float(*inp, volume_decrease);
        });
        let raw = unsafe {
            slice::from_raw_parts(
                pcm_out.as_ptr() as *const u8,
                frame.samples_produced * core::mem::size_of::<DataType>() * 2,
            )
        };

        with_timeout(embassy_time::Duration::from_secs(30), write_all_to_i2s(raw, &mut audio_sender)).await.unwrap();
    }
}

pub async fn write_all_to_i2s(
    to_send: &[u8],
    audio_sender: &mut DmaTransferTxCircular<'_, I2sTx<'_, Async>>,
) {
    let mut written = 0;
    while written < to_send.len() {
        let available = audio_sender.available().unwrap_or(0);
        let len = (to_send.len() - written).min(available);
        let len = len - len % 4;
        if len > 8192 {
            error!("i2s too empty{:?}", &available);
        }

        match audio_sender.push(&to_send[written..written + len]) {
            Ok(n) => {
                written += n;
            }
            Err(x) => {
                error!("{}", x);
            }
        }
        if written < to_send.len() {
            Timer::after_micros(100).await;
        }
    }
}
