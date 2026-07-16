#![no_std]
#![no_main]

use radioalaesp32::prelude::*;
include!("../config.rs");

static COMUNICATION_CHANNEL: CircularBuffer<BUFFER_SIZE> = CircularBuffer::new();
static STACK_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
static PPP_STATE: StaticCell<State<4, 4>> = StaticCell::new();

// Static allocations for TCP client to reduce stack usage
static TCP_CLIENT_STATE: StaticCell<TcpClientState<1, 1500, 4096>> = StaticCell::new();
static HEADER_BUF: StaticCell<[u8; 1024]> = StaticCell::new();

esp_bootloader_esp_idf::esp_app_desc!();
#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let config = HALConfig::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);
    let (writer, reader) = COMUNICATION_CHANNEL.try_split().unwrap();
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    let timer0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timer0.timer0, sw_int.software_interrupt0);
    Timer::after_millis(100).await;
    info!("Embassy initialized!");
    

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
    let networking_peripherals = (
        peripherals.GPIO26,
        peripherals.GPIO27,
        peripherals.GPIO4,
        peripherals.GPIO12,
        peripherals.GPIO5,
        peripherals.UART1,
        writer,
    );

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
                spawner.spawn(audio_main(
                    to_second_core.0,
                    to_second_core.1,
                    to_second_core.2,
                    to_second_core.3,
                    to_second_core.4,
                    to_second_core.5,
                ).unwrap());
            });
        },
    );

    info!("Networking starting on main core");
    Timer::after_millis(1).await;

    info!("setting up modem...");
    let modem = Modem::<3000>::new(
        networking_peripherals.0,
        networking_peripherals.1,
        networking_peripherals.2,
        networking_peripherals.3,
        networking_peripherals.4,
        networking_peripherals.5,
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
    spawner
        .spawn(ppp_runner_task(stack, runner, modem).unwrap());
    info!("network tasks spawned");

    stack.wait_link_up().await;
    info!("PPP link up!");
    stack.wait_config_up().await;
    let config = stack.config_v4().unwrap();
    info!("PPP config: {:?}", config);
    let dns_socket = DnsSocket::new(stack);
    let tcp_state = TCP_CLIENT_STATE.init(TcpClientState::new());
    let client = TcpClient::new(stack, tcp_state);
    let mut http_client = reqwless::client::HttpClient::new(&client, &dns_socket);

    info!("Making request to {}", HOST);
    let mut s = match http_client.request(GET, HOST).await {
        Ok(s) => s,
        Err(e) => {
            info!("{:?}", e);
            Timer::after_millis(1000).await;
            panic!("Failed to make request to {}", HOST);
        }
    
    };

    let header_buf = HEADER_BUF.init([0; 1024]);
    let e = s.send(header_buf).await.unwrap();

    let mut body = e.body().reader();
    let mut writer = networking_peripherals.6;
    info!("request sent, reading response...");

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
async fn net_task(mut runner: NetworkRunner<'static, PPPDevice<'static>>) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn ppp_runner_task(
    stack: Stack<'static>,
    mut runner: PPPRunner<'static>,
    modem: Modem<3000>,
) {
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
