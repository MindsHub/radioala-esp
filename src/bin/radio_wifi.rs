#![no_std]
#![no_main]
#![feature(impl_trait_in_assoc_type)]

extern crate alloc;

use radioalaesp32::prelude::*;
include!("../config.rs");
use esp_alloc::HEAP;

static COMUNICATION_CHANNEL: CircularBuffer<BUFFER_SIZE> = CircularBuffer::new();
static STACK_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
static CONTROLLER: StaticCell<Controller<'static>> = StaticCell::new();

// Static allocations for TCP client to reduce stack usage
static TCP_CLIENT_STATE: StaticCell<TcpClientState<10, 1500, 2048>> = StaticCell::new();
static HEADER_BUF: StaticCell<[u8; 1024]> = StaticCell::new();

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let config = HALConfig::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    // Maximum heap for WiFi driver stability (96KB max for this config)
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64*1000);
    //esp_alloc::psram_allocator!(peripherals.PSRAM, esp_hal::psram);
    //esp_alloc::heap_allocator!(size: 8 * 1024);

    let (writer, reader) = COMUNICATION_CHANNEL.try_split().unwrap();

    let timer0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timer0.timer0);
    Timer::after_millis(100).await;
    info!("Embassy initialized!");

    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);

    // Initialize WiFi controller
    info!("Initializing esp-radio...");
    let esp_radio_controller = CONTROLLER.init(esp_radio::init().unwrap());

    info!("Creating WiFi interface...");
    // Try simpler config - disable AMPDU, small queue, more driver buffers
    // Theory: AMPDU aggregation may be causing driver issues
    let config = WifiConfig::default()
        .with_power_save_mode(esp_radio::wifi::PowerSaveMode::None)
        .with_country_code(
            esp_radio::wifi::CountryInfo::from(*b"IT")
                .with_operating_class(esp_radio::wifi::OperatingClass::AllEnvironments),
        )
        .with_rx_queue_size(512) // Very small queue
        .with_static_rx_buf_num(8) // More static buffers
        .with_dynamic_rx_buf_num(0) // Much larger dynamic pool
        .with_rx_ba_win(16) // Small BA window
        .with_ampdu_rx_enable(true) // Disable AMPDU
        .with_tx_queue_size(8)
        .with_static_tx_buf_num(0)
        .with_dynamic_tx_buf_num(8)
        .with_ampdu_tx_enable(true)
        .with_amsdu_tx_enable(false); // Disable AMSDU

    let (wifi_controller, interfaces) = esp_radio::wifi::new(
        esp_radio_controller,
        peripherals.WIFI,
        config,
        /*WifiConfig{
            power_save_mode: PowerSaveMode::default(),
            country_code: CountryInfo::from(*b"CN"),

            rx_queue_size: 5,
            tx_queue_size: 3,

            static_rx_buf_num: 10,
            dynamic_rx_buf_num: 32,

            static_tx_buf_num: 0,
            dynamic_tx_buf_num: 32,

            ampdu_rx_enable: true,
            ampdu_tx_enable: true,
            amsdu_tx_enable: false,

            rx_ba_win: 6,
        },*/
    )
    .unwrap();

    let wifi_interface = interfaces.sta;

    // Peripherals for second core (audio)
    let to_second_core = (
        peripherals.I2S0,
        peripherals.DMA_I2S0,
        peripherals.GPIO23,
        peripherals.GPIO21,
        peripherals.GPIO19,
        reader,
    );

    // Start second core for audio decoding
    static APP_CORE_STACK: StaticCell<CpuStack<32000>> = StaticCell::new();
    let app_core_stack = APP_CORE_STACK.init(CpuStack::new());

    esp_rtos::start_second_core(
        peripherals.CPU_CTRL,
        sw_int.software_interrupt0,
        sw_int.software_interrupt1,
        app_core_stack,
        move || {
            static EXECUTOR: StaticCell<Executor> = StaticCell::new();
            let executor = EXECUTOR.init(Executor::new());
            executor.run(|spawner| {
                spawner.must_spawn(audio_main(
                    to_second_core.0,
                    to_second_core.1,
                    to_second_core.2,
                    to_second_core.3,
                    to_second_core.4,
                    to_second_core.5,
                ));
            });
        },
    );

    info!("Networking (WiFi) starting on main core");

    // Setup network stack
    let config = StackConfig::dhcpv4(Default::default());
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;

    let (stack, runner) = new_network_stack(
        wifi_interface,
        config,
        STACK_RESOURCES.init(StackResources::new()),
        seed,
    );

    info!("Spawning tasks...");
    spawner.spawn(connection_task(wifi_controller)).unwrap();
    spawner.spawn(net_task(runner)).unwrap();
    info!("Tasks spawned");

    // Wait for WiFi to connect and get IP
    loop {
        if stack.is_link_up() {
            break;
        }
        Timer::after_millis(500).await;
    }
    info!("WiFi link up!");

    info!("Waiting for IP address...");
    loop {
        if let Some(config) = stack.config_v4() {
            info!("Got IP: {:?}", config.address);
            break;
        }
        Timer::after_millis(500).await;
    }
    info!("WiFi config up!");

    // Make HTTP request - no timeout like PPP version for stable streaming
    let dns_socket = DnsSocket::new(stack);
    let tcp_state = TCP_CLIENT_STATE.init(TcpClientState::new());
    let client = TcpClient::new(stack, tcp_state);
    //client.set_timeout(Some(Duration::from_millis(200)));
    // No timeout set - let connection persist like PPP version
    let mut http_client = reqwless::client::HttpClient::new(&client, &dns_socket);

    let header_buf = HEADER_BUF.init([0; 1024]);

    info!("Making request to {}", HOST);

    let mut s = http_client.request(GET, HOST).await.unwrap();

    let e = s.send(header_buf).await.unwrap();

    let mut body = e.body().reader();
    let mut writer = writer;
    info!("request sent, reading response...");

    // Track reads to detect stalls
    let mut total_bytes: u64 = 0;
    let mut read_count: u32 = 0;
    let mut consecutive_zeros: u32 = 0;

    loop {
        let mut grant = loop {
            match writer.grant_exact(1500) {
                Ok(x) => break x,
                Err(_) => {
                    // Buffer full, yield to let audio task consume
                    Timer::after_millis(1).await;
                }
            }
        };

        // Use timeout to detect complete stalls
        let read_result = with_timeout(Duration::from_secs(5), body.read(&mut grant)).await;

        let x = match read_result {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => {
                error!("Read error",);
                Timer::after_millis(100).await;
                continue;
            }
            Err(_timeout) => {
                let heap_free = HEAP.free();
                let heap_used = HEAP.used();
                warn!(
                    "Read timeout after {} bytes - WiFi may be stalled. Heap: {}B free, {}B used",
                    total_bytes, heap_free, heap_used
                );
                // Yield heavily to let WiFi driver recover
                Timer::after_millis(100).await;
                continue;
            }
        };

        if x == 0 {
            consecutive_zeros += 1;
            if consecutive_zeros % 100 == 0 {
                warn!(
                    "Stall: {} consecutive zero reads after {} bytes",
                    consecutive_zeros, total_bytes
                );
            }
            // Yield to let the network stack run
            Timer::after_millis(10).await;
            continue;
        }

        consecutive_zeros = 0;
        total_bytes += x as u64;
        read_count += 1;
        if read_count % 1000 == 0 {
            let heap_free = HEAP.free();
            let heap_used = HEAP.used();
            info!(
                "Network: {} bytes received in {} reads, heap: {}B free, {}B used",
                total_bytes, read_count, heap_free, heap_used
            );
        }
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
) {
    run_webradio::<BUFFER_SIZE, i16>(
        i2s0,
        dma_i2s0,
        gpio23.degrade(),
        gpio21.degrade(),
        gpio19.degrade(),
        reader,
        VOLUME_DECREASE,
    )
    .await;
}

#[embassy_executor::task]
async fn connection_task(mut controller: WifiController<'static>) {
    info!("Starting WiFi connection task");
    loop {
        if matches!(controller.is_connected(), Ok(true)) {
            // Wait until we're no longer connected
            controller.wait_for_event(WifiEvent::StaDisconnected).await;
            Timer::after_millis(5000).await;
        }

        if !matches!(controller.is_started(), Ok(true)) {
            let client_config = ClientConfig::default()
                .with_ssid(alloc::string::String::from(SSID))
                .with_password(alloc::string::String::from(PASSWORD))
                .with_failure_retry_cnt(3)
                .with_listen_interval(1);
            controller
                .set_config(&ModeConfig::Client(client_config))
                .unwrap();
            info!("Starting WiFi...");
            controller.start_async().await.unwrap();
            info!("WiFi started!");
        }

        info!("Connecting to WiFi...");
        match controller.connect_async().await {
            Ok(_) => info!("WiFi connected!"),
            Err(_e) => {
                info!("Failed to connect to WiFi");
                Timer::after_millis(5000).await;
            }
        }
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: NetworkRunner<'static, WifiDevice<'static>>) -> ! {
    runner.run().await
}
