#![no_std]

mod bootstrap;
mod config;
pub mod high_level;
pub use config::*;
extern crate alloc;
pub mod prelude;
use crate::prelude::*;

async fn wait_for_write<const BUFFER_SIZE: usize>(
    writer: &mut CircularBufferProducer<'static, BUFFER_SIZE>,
    amount: usize,
) -> CircularBufferGrantW<'static, BUFFER_SIZE> {
    loop {
        match writer.grant_exact(amount) {
            Ok(x) => return x,
            Err(_) => {
                Timer::after_millis(1).await;
            }
        }
    }
}

pub fn extract_header(headers: HeaderIterator) -> Option<StreamInfo> {
    let header = headers
        .filter_map(|(name, value)| {
            if name.eq_ignore_ascii_case("ice-audio-info") {
                Some(value)
            } else {
                None
            }
        })
        .next()?;

    let header = core::str::from_utf8(header).ok()?;
    let mut channels = 1;
    let mut sample_rate = 44100;
    let mut bit_rate = 128;
    for part in header.split(';') {
        let mut kv = part.split('=');
        let key = kv.next()?.trim();
        let value = kv.next()?.trim();
        match key {
            "channels" => {
                channels = value.parse().unwrap_or(1);
            }
            "samplerate" => {
                sample_rate = value.parse().unwrap_or(44100);
            }
            "bitrate" => {
                bit_rate = value.parse().unwrap_or(128);
            }
            _ => {}
        }
    }
    Some(StreamInfo {
        sample_rate,
        channels,
        bit_rate,
    })
}

pub async fn tcp_handler_high_priority<const SIZE: usize>(
    stack: Stack<'static>,
    mut writer: CircularBufferProducer<'static, SIZE>,
    host: &str,
    stream_info: &'static OnceLock<StreamInfo>,
) -> ! {
    let dns_socket = DnsSocket::new(stack);
    let state: TcpClientState<2, 1500, 16384> = TcpClientState::new();
    let client = TcpClient::new(stack, &state);
    let mut t = reqwless::client::HttpClient::new(&client, &dns_socket);
    info!("Making request to {}", host);

    let mut s = t
        .request(reqwless::request::Method::GET, host)
        .await
        .unwrap();

    let mut header_buf = [0; 1024];
    let e = s.send(&mut header_buf).await.unwrap();

    let real_stream_info = extract_header(e.headers()).unwrap_or_default();

    info!("Received ice-audio-info header: {}", real_stream_info);
    stream_info.init(real_stream_info).unwrap();
    let mut body = e.body().reader();
    info!("request sent, reading response...");

    loop {
        let mut grant = wait_for_write(&mut writer, 1500).await;
        let x = body.read(&mut grant).await.unwrap();
        grant.commit(x);
    }
}

use esp_hal::peripherals::I2S0;

/// Tunes the I2S0 clock to an absolute target frequency using esp-hal's exact fixed-point math.
///
/// * `target_rate_hz` - Absolute frequency (e.g., 44100, 44200, etc.)
/// * `data_bits` - Bits per sample (e.g., 16, 24, 32)
/// * `channels` - Number of channels (usually 2 for stereo)
pub fn tune_i2s0_absolute_exact(target_rate_hz: u32, data_bits: u8, channels: u8) {
    // 1. esp-hal's fixed-point calculation block
    let mclk_multiple = if data_bits == 24 { 192 } else { 256 };
    let sclk = 160_000_000; // I2S_SCLK for ESP32 is fixed at 160MHz (PLL_D2_CLK)

    let bclk = target_rate_hz * channels as u32 * data_bits as u32;
    let mclk = target_rate_hz * mclk_multiple;

    let bclk_divider = mclk / bclk;
    let mut mclk_divider = sclk / mclk;

    let mut denominator: u32 = 1; // Default to 1 to avoid div by zero in hardware
    let mut numerator: u32 = 0;

    let freq_diff = sclk.abs_diff(mclk * mclk_divider);

    if freq_diff != 0 {
        let decimal = freq_diff as u64 * 10000 / mclk as u64;

        // Carry bit if the decimal is greater than 1.0 - 1.0 / (63.0 * 2) = 125.0 / 126.0
        if decimal > 1250000 / 126 {
            mclk_divider += 1;
        } else {
            let mut min: u32 = !0;
            let i2s_ll_mclk_divider_max = 63; // ESP32 denominator is 6-bit

            for a in 2..=i2s_ll_mclk_divider_max {
                let b = (a as u64) * (freq_diff as u64 * 10000u64 / mclk as u64) + 5000;
                let ma = ((freq_diff as u64 * 10000u64 * a as u64) / 10000) as u32;
                let mb = (mclk as u64 * (b / 10000)) as u32;

                if ma == mb {
                    denominator = a as u32;
                    numerator = (b / 10000) as u32;
                    break;
                }

                if mb.abs_diff(ma) < min {
                    denominator = a as u32;
                    numerator = (b / 10000) as u32;
                    min = mb.abs_diff(ma);
                }
            }
        }
    }

    // 2. Apply the calculated dividers safely to the registers
    let i2s0 = I2S0::regs();

    // Map calculated values to ESP32 clock registers:
    // mclk_divider -> clkm_div_num (N)
    // numerator -> clkm_div_b (B)
    // denominator -> clkm_div_a (A)
    i2s0.clkm_conf().modify(|r, w| unsafe {
        w.bits(r.bits()) // Preserve existing flags like clka_ena
            .clkm_div_num()
            .bits(mclk_divider as u8)
            .clkm_div_b()
            .bits(numerator as u8)
            .clkm_div_a()
            .bits(denominator as u8)
    });

    // Map bclk_divider to the TX/RX bit clock configuration
    i2s0.sample_rate_conf().modify(|r, w| unsafe {
        w.bits(r.bits()) // Preserve formatting flags
            .tx_bck_div_num()
            .bits(bclk_divider as u8)
            .rx_bck_div_num()
            .bits(bclk_divider as u8)
    });
}
