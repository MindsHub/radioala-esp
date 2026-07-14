#![no_std]

mod bootstrap;
pub mod high_level;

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
use embedded_io_async_07::Read;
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
