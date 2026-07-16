
use crate::prelude::*;

pub trait I2SDataType: Copy + Default {
    const DATA_TYPE: DataFormat;
    fn from_float(f: f32, volume: u8) -> Self;
}
impl I2SDataType for i16 {
    const DATA_TYPE: DataFormat = DataFormat::Data16Channel16;
    #[inline(always)]
    fn from_float(f: f32, volume: u8) -> Self {
        (f * ((1 << (Self::DATA_TYPE.data_bits() - volume)) - 1) as f32) as i16
    }
}
impl I2SDataType for i32 {
    const DATA_TYPE: DataFormat = DataFormat::Data32Channel32;
    #[inline(always)]
    fn from_float(f: f32, volume: u8) -> Self {
        (f * ((1 << (Self::DATA_TYPE.data_bits() - volume)) - 1) as f32) as i32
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
    let (tx_buffer, tx_descriptors, _, _) = dma_buffers!(MAX_SAMPLES_PER_FRAME * 2 * 4, 0);
    let config = I2sConfig::new_tdm_philips()
            .with_sample_rate(Rate::from_hz(info.sample_rate))
            .with_data_format(DataType::DATA_TYPE)
            .with_channels(Channels::STEREO);
    let tx_builder = I2s::new(
        i2s0,
        dma_i2s0,
        config,
    )
    .unwrap()
    .into_async()
    .i2s_tx;
    let tx = tx_builder
        .with_dout(out)
        .with_ws(ws)
        .with_bclk(sck)
        .build(tx_descriptors);
    
    //let audio_sender = tx.write_dma_circular(tx_buffer).unwrap();
    (tx, tx_buffer)
}

pub async fn run_webradio<const SIZE: usize, DataType: I2SDataType>(
    i2s0: I2S0<'static>,
    dma_i2s0: DMA_I2S0<'static>,
    out: AnyPin<'static>,
    ws: AnyPin<'static>,
    sck: AnyPin<'static>,
    reader: CircularBufferConsumer<'static, SIZE>,
    volume_decrease: u8,
) -> ! {
    info!("Starting webradio task...");

    let mut reserve_buffer = [0; 2048];

    let mut pcm = [0.0; MAX_SAMPLES_PER_FRAME];
    let mut pcm_out = [DataType::default(); MAX_SAMPLES_PER_FRAME];
    let mut decoder = Decoder::new();
    let mut buffer_reader = Reader::<2048, SIZE> {
        buffer: reader,
        tmp: &mut reserve_buffer,
        tmp_start: None,
        decoder: &mut decoder,
    };

    buffer_reader.wait_for_half_full().await;
    let r = loop {
        let x = buffer_reader.audio_decode(&mut pcm).await;
        match x {
            Ok(frame) => break frame,
            Err(e) => {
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
    buffer_reader.wait_for_half_full().await;
    let start = Instant::now();
    let mut decoded = 0;

    let mut error_count = 0;
    //let mut prev_frame = Instant::now();
    //unsafe{force_i2s0_frequency(stream_info.sample_rate, DataType::DATA_TYPE.data_bits() as u32, stream_info.channels as u32)};
    loop {
        let frame = match buffer_reader.audio_decode(&mut pcm).await {
            Ok(frame) => frame,
            Err(e) => {
                error_count += 1;
                error!("Error decoding MP3 frame: {:?}", e);
                // After many consecutive errors, wait for buffer to fill again
                // This handles reconnection scenarios where the buffer starves
                if error_count > 5000 {
                    panic!("Too many decoding errors, stopping playback.");
                    //buffer_reader.wait_for_half_full().await;
                    //error_count = 0;
                }
                Timer::after_millis(10).await;

                continue;
            }
        };
        error_count = 0; // Reset on successful decode

        //IO THINGS
        decoded += 1;
        if decoded % 100 == 0 {
            let late = (decoded as i64 * frame.samples_produced as i64 * 1000)
                / frame.sample_rate as i64
                - start.elapsed().as_millis() as i64;
            let buffer = buffer_reader
                .buffer
                .split_read()
                .map(|x| x.combined_len())
                .unwrap_or(0);
            if late< -3000{
                panic!("too late");
            }
            info!(
                "decoded:{} elapsed:{} {}ksamples/s late {}ms, bytes in buff: {}",
                decoded,
                start.elapsed().as_millis(),
                decoded as f32 * frame.samples_produced as f32 / start.elapsed().as_millis() as f32,
                late,
                buffer
            );
        }

        //
        pcm_out.iter_mut().zip(pcm.iter()).for_each(|(out, inp)| {
            //*out = (*inp * 32767.0) as i16;
            *out = DataType::from_float(*inp, volume_decrease);
        });
        let raw = unsafe {
            slice::from_raw_parts(
                pcm_out.as_ptr() as *const u8,
                frame.samples_produced * core::mem::size_of::<DataType>() * 2,
            )
        };

        write_all_to_i2s(raw, &mut audio_sender);
    }
}

pub fn write_all_to_i2s(
    to_send: &[u8],
    audio_sender: &mut DmaTransferTxCircular<'_, I2sTx<'_, Async>>,
) {
    let mut written = 0;
    while written < to_send.len() {
        match audio_sender.push_with(|out| {
            let len = (to_send.len() - written).min(out.len());
            out[..len].copy_from_slice(&to_send[written..written + len]);
            len
        }) {
            Ok(n) => {
                written += n;
            }
            //Err(DmaError::Late) => continue,
            Err(x) => {
                error!("{}", x);
                //Timer::after_micros(1000).await;
            }
        }
    }
}
