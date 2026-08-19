#![no_std]
#![feature(never_type)]
#![feature(trivial_bounds)]
mod bootstrap;
pub mod config;
pub mod high_level;
extern crate alloc;
pub mod prelude;
use crate::{high_level::storage::Settings, prelude::*};

#[inline(always)]
pub async fn tcp_handler<
    const TCP_N: usize,
    const TCP_TX: usize,
    const TCP_RX: usize,
    const BUFFER_SIZE: usize,
>(
    stack: Stack<'static>,
    tcp_state: &TcpClientState<TCP_N, TCP_TX, TCP_RX>,
    mut writer: CircularBufferProducer<'static, BUFFER_SIZE>,
    header_buf: &mut [u8],
    settings: Settings,
) -> ! {
    let dns_socket = DnsSocket::new(stack);
    let mut client = TcpClient::new(stack, tcp_state);
    client.set_timeout(Some(Duration::from_secs(1)));
    let mut http_client = reqwless::client::HttpClient::new(&client, &dns_socket);
    info!("Making request to {}", settings.host.as_str());
    let mut s = match http_client.request(GET, settings.host.as_str()).await {
        Ok(s) => s,
        Err(e) => {
            info!("{:?}", e);
            Timer::after_millis(1000).await;
            panic!("Failed to make request to {}", settings.host.as_str());
        }
    };

    let e = s.send(header_buf).await;
    info!("Response: {:?}", e);
    Timer::after_millis(1000).await;
    let e = e.unwrap();
    let mut body = e.body().reader();
    loop {
        let mut grant = loop {
            match writer.grant_exact(1500) {
                Ok(x) => break x,
                Err(_) => {
                    Timer::after_millis(1).await;
                }
            }
        };
        let x = body.read(&mut grant).await.unwrap();
        grant.commit(x);
    }
}
