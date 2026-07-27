#![no_std]
#![no_main]

extern crate alloc;
use alloc::boxed::Box;
use embassy_net::tcp::TcpSocket;
use embedded_tls::{TlsConfig, TlsConnection, TlsContext, UnsecureProvider};
use high_level::crypto_cyphers::ChaCha20Poly1305Sha256;
use high_level::crypto_cyphers::RngBridge;
use high_level::storage::Memory;
use high_level::stream_logger::StreamLogger;
use minimq::{Buffers, ConfigBuilder, ConnectEvent, Publication, Session, TopicFilter};
use radioalaesp32::prelude::*;

static COMUNICATION_CHANNEL: CircularBuffer<BUFFER_SIZE> = CircularBuffer::new();
static STACK_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
static PPP_STATE: StaticCell<State<4, 4>> = StaticCell::new();

// Static allocations for TCP client to reduce stack usage
static TCP_CLIENT_STATE: StaticCell<TcpClientState<1, 1500, 8192>> = StaticCell::new();
static HEADER_BUF: StaticCell<[u8; 1024]> = StaticCell::new();

static RX_TLS_TCP_BUFFER: StaticCell<[u8; TCP_BUFF_SIZE]> = StaticCell::new();
static TX_TLS_TCP_BUFFER: StaticCell<[u8; TCP_BUFF_SIZE]> = StaticCell::new();

esp_bootloader_esp_idf::esp_app_desc!();
#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let config = HALConfig::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);
    let (mut writer, reader) = COMUNICATION_CHANNEL.try_split().unwrap();
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    let timer0 = TimerGroup::new(peripherals.TIMG0);
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64 * 1024);
    esp_rtos::start(timer0.timer0, sw_int.software_interrupt0);
    Timer::after_millis(100).await;
    info!("Embassy initialized!");
    let mut memory = Memory::new(peripherals.FLASH).unwrap();
    let settings = memory.load_settings().unwrap();
    error!("Loaded settings: {:?}", settings);

    // Peripherals for second core (audio) - I2S will be initialized on second core
    let to_second_core = (
        peripherals.I2S0,
        peripherals.DMA_I2S0,
        peripherals.GPIO23,
        peripherals.GPIO21,
        peripherals.GPIO19,
        reader,
    );

    // Peripherals for networking on main core

    // Start second core for audio decoding
    static APP_CORE_STACK: StaticCell<CpuStack<32000>> = StaticCell::new();
    let app_core_stack = APP_CORE_STACK.init(CpuStack::new());

    esp_rtos::start_second_core(
        peripherals.CPU_CTRL,
        sw_int.software_interrupt1,
        app_core_stack,
        move || {
            static EXECUTOR: StaticCell<Executor> = StaticCell::new();
            let executor = EXECUTOR.init(Executor::new());
            executor.run(|spawner| {
                spawner.spawn(
                    audio_main(
                        to_second_core.0,
                        to_second_core.1,
                        to_second_core.2,
                        to_second_core.3,
                        to_second_core.4,
                        to_second_core.5,
                        settings.volume_decreases,
                    )
                    .unwrap(),
                );
            });
        },
    );

    info!("Networking starting on main core");
    Timer::after_millis(1).await;

    info!("setting up modem...");
    let modem = Modem::<512>::new(
        peripherals.GPIO26,
        peripherals.GPIO27,
        peripherals.GPIO4,
        peripherals.GPIO12,
        peripherals.GPIO5,
        peripherals.UART1,
        APN,
    )
    .await;
    info!("Modem setup complete");
    Timer::after_millis(10).await;

    let state = PPP_STATE.init(State::<4, 4>::new());
    let (device, runner) = new_PPP_driver(state);

    let (stack, net_runner) = new_network_stack(
        device,
        StackConfig::default(),
        STACK_RESOURCES.init(StackResources::new()),
        17,
    );

    info!("spawning network tasks on main core");
    spawner.spawn(net_task(net_runner).unwrap());
    spawner.spawn(ppp_runner_task(stack, runner, modem).unwrap());
    info!("network tasks spawned");

    stack.wait_link_up().await;
    info!("PPP link up!");
    stack.wait_config_up().await;
    let config = stack.config_v4().unwrap();
    info!("PPP config: {:?}", config);
    let dns_socket = DnsSocket::new(stack);
    let tcp_state = TCP_CLIENT_STATE.init(TcpClientState::new());
    let mut client = TcpClient::new(stack, tcp_state);
    client.set_timeout(Some(Duration::from_secs(5)));
    let mut http_client = reqwless::client::HttpClient::new(&client, &dns_socket);

    //addr.try_into()

    spawner.spawn(mqtt_task(stack, "insigno.mindshub.it", 8883, memory).unwrap());
    Timer::after_secs(5).await;

    info!("Making request to {}", settings.host.as_str());
    let mut s = match http_client.request(GET, settings.host.as_str()).await {
        Ok(s) => s,
        Err(e) => {
            info!("{:?}", e);
            Timer::after_millis(1000).await;
            panic!("Failed to make request to {}", settings.host.as_str());
        }
    };

    let header_buf = HEADER_BUF.init([0; 1024]);
    let e = s.send(header_buf).await.unwrap();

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

#[embassy_executor::task]
async fn audio_main(
    i2s0: esp_hal::peripherals::I2S0<'static>,
    dma_i2s0: esp_hal::peripherals::DMA_I2S0<'static>,
    gpio23: esp_hal::peripherals::GPIO23<'static>,
    gpio21: esp_hal::peripherals::GPIO21<'static>,
    gpio19: esp_hal::peripherals::GPIO19<'static>,
    reader: CircularBufferConsumer<'static, BUFFER_SIZE>,
    volume_decreases: u8,
) {
    run_webradio::<BUFFER_SIZE, i16>(
        i2s0,
        dma_i2s0,
        gpio23.degrade(),
        gpio21.degrade(),
        gpio19.degrade(),
        reader,
        volume_decreases,
    )
    .await;
}

#[embassy_executor::task]
async fn net_task(mut runner: NetworkRunner<'static, PPPDevice<'static>>) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn ppp_runner_task(stack: Stack<'static>, mut runner: PPPRunner<'static>, modem: Modem<512>) {
    let cfg = PPPConfig {
        username: b"",
        password: b"",
    };
    info!("Starting PPP runner...");
    let on_ipv4 = |ipv4: Ipv4Status| {
        info!("=== PPP config callback invoked! ===");
        let Some(addr) = ipv4.address else {
            warn!("PPP did not provide an IP address.");
            return;
        };

        info!("PPP provided IP: {:?}", addr);
        let mut dns_servers = Vec::<Ipv4Addr, 3>::new();
        for s in ipv4.dns_servers.iter().flatten() {
            info!("DNS server: {:?}", s);
            let _ = dns_servers.push(*s);
        }
        // don't do much, it is possible to analyze DNS and more, but it is better to use the provided ones.
        let config = ConfigV4::Static(StaticConfigV4 {
            address: Ipv4Cidr::new(addr, 0),
            gateway: None,
            dns_servers: dns_servers.into_iter().collect(),
        });
        stack.set_config_v4(config);
        info!("=== IPv4 config set! ===");
    };
    let result = runner.run(modem, cfg, on_ipv4).await;

    panic!("PPP runner exited with result: {:?}", result);
}

#[embassy_executor::task]
async fn mqtt_task(
    stack: Stack<'static>,
    broker_domain: &'static str,
    port: u16,
    mut memory: Memory,
) {
    let addr = stack
        .dns_query(broker_domain, embassy_net::dns::DnsQueryType::A)
        .await
        .unwrap();
    info!("MQTT broker resolved to: {:?}", addr);
    let addr = addr[0];

    //reading settings from flash
    let broker_endpoint = (addr, port);
    let mut settings = memory.load_settings().unwrap();

    //creating buffers
    let rx_tcp_buffer = RX_TLS_TCP_BUFFER.init_with(|| [0u8; TCP_BUFF_SIZE]);
    let tx_tcp_buffer = TX_TLS_TCP_BUFFER.init_with(|| [0u8; TCP_BUFF_SIZE]);
    let mut rx_tls_buffer = Box::new([0u8; TLS_BUFF_SIZE]);
    let mut tx_tls_buffer = Box::new([0u8; TLS_BUFF_SIZE]);

    //creating tcp socket
    let mut socket = TcpSocket::new(stack, rx_tcp_buffer, tx_tcp_buffer);
    if socket.connect(broker_endpoint).await.is_err() {
        defmt::error!("Errore di connessione TCP");
        return;
    }

    //load tls certificate
    let ca = embedded_tls::Certificate::X509(include_bytes!("../../cert/ca.der"));
    let config = TlsConfig::new()
        .with_ca(ca)
        .with_server_name("insigno.mindshub.it");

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
        return;
    }
    defmt::info!("Connessione TLS stabilita con successo!");
    let rx = &mut [0u8; MQTT_BUFF_SIZE];
    let tx = &mut [0u8; MQTT_BUFF_SIZE];

    //initialize mqtt session
    let mut session = Session::new(
        ConfigBuilder::new(Buffers::new(rx, tx))
            .auth(MQTT_USER, MQTT_PASSWORD.as_bytes())
            .unwrap()
            .client_id(settings.name.as_str())
            .unwrap()
            .keepalive_interval(30),
    );
    let logged_tls = StreamLogger::new(tls_connection);
    // `connect` returns a connection handle that owns the transport and borrows
    // the session. Dropping it at the end of the loop releases both for the next
    // reconnect.
    let mut conn = session.connect(logged_tls).await.unwrap();
    let mut tmp_topic = heapless::String::<32>::new();
    let mut tmp_payload = heapless::String::<32>::new();
    let mut name_topic = heapless::String::<32>::new();
    write!(name_topic, "{}/name", settings.name.as_str()).unwrap();
    let mut volume_topic = heapless::String::<32>::new();
    write!(volume_topic, "{}/volume", settings.name.as_str()).unwrap();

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
            .await
            .unwrap();
            tmp_topic.clear();
            write!(tmp_topic, "{}/reboots", settings.name.as_str()).unwrap();
            tmp_payload.clear();
            write!(tmp_payload, "{}", settings.reboots).unwrap();
            conn.publish(Publication::retain(Publication::new(
                &tmp_topic,
                tmp_payload.as_bytes(),
            )))
            .await
            .unwrap();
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
                            .unwrap();
                        memory.set_settings(&settings).unwrap();
                        error!("Settings updated{:?}, rebooting...", settings);
                        Timer::after_millis(1000).await;
                        panic!("Rebooting...");
                    } else {
                        error!(
                            "Received same host: {:?}",
                            core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8")
                        );
                    }
                    //error!("{:?}", message.payload());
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
                            .unwrap();
                        memory.set_settings(&settings).unwrap();
                        error!("Settings updated{:?}, rebooting...", settings);
                        Timer::after_millis(1000).await;
                        panic!("Rebooting...");
                    }
                } else if message.topic() == volume_topic {
                    tmp_payload.clear();
                    write!(tmp_payload, "{}", settings.volume_decreases).unwrap();
                    if message.payload() != tmp_payload.as_bytes() {
                        error!(
                            "Received new volume decreases: {:?}",
                            core::str::from_utf8(message.payload()).unwrap_or("Invalid UTF-8")
                        );
                        settings.volume_decreases = core::str::from_utf8(message.payload())
                            .unwrap_or("Invalid UTF-8")
                            .parse()
                            .unwrap_or(DEFAULT_VOLUME_DECREASE);
                        memory.set_settings(&settings).unwrap();
                        error!("Settings updated{:?}, rebooting...", settings);
                        Timer::after_millis(1000).await;
                        panic!("Rebooting...");
                    }
                }
            }
            Err(minimq::Error::Disconnected) => break,
            Err(_) => {
                error!("TLS/MQTT error");
                return;
            }
        }
    }
}
