use crate::high_level::storage::Memory;
use alloc::boxed::Box;
use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embedded_tls::{TlsConfig, TlsConnection, TlsContext, UnsecureProvider};
use minimq::{Buffers, ConfigBuilder, ConnectEvent, Publication, Session, TopicFilter};

use super::crypto_cyphers::ChaCha20Poly1305Sha256;
use super::crypto_cyphers::RngBridge;
use super::stream_logger::StreamLogger;
use crate::config::DEFAULT_VOLUME_DECREASE;
use crate::prelude::*;

#[derive(thiserror::Error, Debug, defmt::Format)]
pub enum MqttError {
    #[error("Connection error")]
    ConnectionError,
    #[error("TLS handshake error")]
    TlsHandshakeError,
    #[error("MQTT error: {0}")]
    MqttError(#[from] minimq::Error<embedded_tls::TlsError>),
    #[error("DNS error {0:?}")]
    DnsError(embassy_net::dns::Error),
    #[error("Storage error {0:?}")]
    StorageError(#[from] esp_nvs::error::Error),
    #[error("Config error {0:?}")]
    ConfigError(#[from] minimq::ConfigError),
    #[error("Format error {0:?}")]
    FormatError(#[from] core::fmt::Error),
    #[error("Publish error")]
    PubError(
        #[from]
        #[defmt(Debug2Format)]
        minimq::PubError<(), embedded_tls::TlsError>,
    ),
    #[error("String formatting Error")]
    StringFormatError,
}
impl From<embassy_net::dns::Error> for MqttError {
    fn from(err: embassy_net::dns::Error) -> Self {
        MqttError::DnsError(err)
    }
}

#[inline(always)]
pub async fn mqtt_task<
    const TCP_BUFF_SIZE: usize,
    const TLS_BUFF_SIZE: usize,
    const MQTT_BUFF_SIZE: usize,
>(
    stack: Stack<'static>,
    broker_domain: &'static str,
    port: u16,
    mut memory: Memory,
    rx_tcp_buffer: &'static mut [u8; TCP_BUFF_SIZE],
    tx_tcp_buffer: &'static mut [u8; TCP_BUFF_SIZE],
    mqtt_user: &'static str,
    mqtt_password: &'static str,
) -> Result<!, MqttError> {
    let addr = stack
        .dns_query(broker_domain, embassy_net::dns::DnsQueryType::A)
        .await?;
    info!("MQTT broker resolved to: {:?}", addr);
    let addr = addr[0];

    //reading settings from flash
    let broker_endpoint = (addr, port);
    let mut settings = memory.load_settings()?;

    //creating buffers
    let mut rx_tls_buffer = Box::new([0u8; TLS_BUFF_SIZE]);
    let mut tx_tls_buffer = Box::new([0u8; TLS_BUFF_SIZE]);

    //creating tcp socket
    let mut socket = TcpSocket::new(stack, rx_tcp_buffer, tx_tcp_buffer);
    if socket.connect(broker_endpoint).await.is_err() {
        defmt::error!("Errore di connessione TCP");
        return Err(MqttError::ConnectionError);
    }

    //load tls certificate
    let config = TlsConfig::new();

    //initialize tls connection
    let mut tls_connection =
        TlsConnection::new(socket, rx_tls_buffer.as_mut(), tx_tls_buffer.as_mut());
    let mut provider = UnsecureProvider::new::<ChaCha20Poly1305Sha256>(RngBridge::default());

    //perform tls handshake
    let handshake_result = tls_connection
        .open(TlsContext::new(&config, &mut provider))
        .await;

    if handshake_result.is_err() {
        defmt::error!("Handshake TLS fallito {:?}", "e");
        return Err(MqttError::TlsHandshakeError);
    }
    defmt::info!("Connessione TLS stabilita con successo!");
    let rx = &mut [0u8; MQTT_BUFF_SIZE];
    let tx = &mut [0u8; MQTT_BUFF_SIZE];

    //initialize mqtt session
    let mut session = Session::new(
        ConfigBuilder::new(Buffers::new(rx, tx))
            .auth(mqtt_user, mqtt_password.as_bytes())?
            .client_id(settings.name.as_str())?
            .keepalive_interval(30),
    );
    let logged_tls = StreamLogger::new(tls_connection);
    // `connect` returns a connection handle that owns the transport and borrows
    // the session. Dropping it at the end of the loop releases both for the next
    // reconnect.
    let mut conn = session.connect(logged_tls).await?;
    let mut tmp_topic = heapless::String::<32>::new();
    let mut tmp_payload = heapless::String::<32>::new();
    let mut name_topic = heapless::String::<32>::new();
    write!(name_topic, "{}/name", settings.name.as_str())?;
    let mut volume_topic = heapless::String::<32>::new();
    write!(volume_topic, "{}/volume", settings.name.as_str())?;

    match conn.connect_event() {
        ConnectEvent::Connected => {
            conn.subscribe(
                &[
                    TopicFilter::new("settings/url"),
                    TopicFilter::new(&name_topic),
                    TopicFilter::new(&volume_topic),
                ],
                &[],
            )
            .await?;
            tmp_topic.clear();
            write!(tmp_topic, "{}/reboots", settings.name.as_str())?;
            tmp_payload.clear();
            write!(tmp_payload, "{}", settings.reboots)?;
            conn.publish(Publication::retain(Publication::new(
                &tmp_topic,
                tmp_payload.as_bytes(),
            )))
            .await?;
        }
        ConnectEvent::Reconnected => {}
    }

    loop {
        match conn.recv().await {
            Ok(message) => {
                if message.topic() == "settings/url" {
                    if message.payload() != settings.host.as_bytes() {
                        error!(
                            "Received new host: {:?}",
                            core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8")
                        );
                        settings.host.clear();
                        settings
                            .host
                            .push_str(
                                core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8"),
                            )
                            .map_err(|_| MqttError::StringFormatError)?;
                        memory.set_settings(&settings)?;
                        error!("Settings updated{:?}, rebooting...", settings);
                        Timer::after_millis(1000).await;
                        panic!("Rebooting...");
                    } else {
                        error!(
                            "Received same host: {:?}",
                            core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8")
                        );
                    }
                } else if message.topic() == name_topic {
                    if message.payload() != settings.name.as_bytes() {
                        error!(
                            "Received new name: {:?}",
                            core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8")
                        );
                        settings.name.clear();
                        settings
                            .name
                            .push_str(
                                core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8"),
                            )
                            .map_err(|_| MqttError::StringFormatError)?;
                        memory.set_settings(&settings)?;
                        error!("Settings updated{:?}, rebooting...", settings);
                        Timer::after_millis(1000).await;
                        panic!("Rebooting...");
                    }
                } else if message.topic() == volume_topic {
                    tmp_payload.clear();
                    write!(tmp_payload, "{}", settings.volume_decreases)?;
                    if message.payload() != tmp_payload.as_bytes() {
                        error!(
                            "Received new volume decreases: {:?}",
                            core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8")
                        );
                        settings.volume_decreases = core::str::from_utf8(message.payload())
                            .unwrap_or("Invalid UTF-8")
                            .parse()
                            .unwrap_or(DEFAULT_VOLUME_DECREASE);
                        memory.set_settings(&settings)?;
                        error!("Settings updated{:?}, rebooting...", settings);
                        Timer::after_millis(1000).await;
                        panic!("Rebooting...");
                    }
                }
            }
            Err(e) => {
                error!("TLS/MQTT error");
                return Err(e.into());
            }
        }
    }
}
