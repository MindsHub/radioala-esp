#![no_std]
#![no_main]

extern crate alloc;

use esp_hal::{clock::ClockConfig, peripherals::{DMA_I2S0, GPIO19, GPIO21, GPIO23, I2S0}};
use high_level::storage::Memory;

use radioalaesp32::config::{APN, AUDIO_ROLL_BUFF_SIZE, BUFFER_SIZE};
#[cfg(feature = "mqtt")]
use radioalaesp32::config::{
    MQTT_BUFF_SIZE, MQTT_HOST, MQTT_PASSWORD, MQTT_PORT, MQTT_USER, TCP_BUFF_SIZE, TLS_BUFF_SIZE,
};
use radioalaesp32::prelude::*;

static COMUNICATION_CHANNEL: CircularBuffer<BUFFER_SIZE> = CircularBuffer::new();
static STACK_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
static PPP_STATE: StaticCell<State<4, 4>> = StaticCell::new();

// Static allocations for TCP client to reduce stack usage
static TCP_CLIENT_STATE: StaticCell<TcpClientState<1, 2048, 16384>> = StaticCell::new();
static HEADER_BUF: StaticCell<[u8; 1024]> = StaticCell::new();
#[cfg(feature = "mqtt")]
static RX_TLS_TCP_BUFFER: StaticCell<[u8; TCP_BUFF_SIZE]> = StaticCell::new();
#[cfg(feature = "mqtt")]
static TX_TLS_TCP_BUFFER: StaticCell<[u8; TCP_BUFF_SIZE]> = StaticCell::new();

esp_bootloader_esp_idf::esp_app_desc!();
#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let clock_config: ClockConfig = CpuClock::max().into();

    let config = HALConfig::default().with_cpu_clock(clock_config);
    
    let peripherals = esp_hal::init(config);

    let (writer, reader) = COMUNICATION_CHANNEL.try_split().unwrap();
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

    

    info!("setting up modem...");
    let modem = Modem::<512>::new(
        peripherals.GPIO26,
        peripherals.GPIO27,
        peripherals.GPIO4,
        peripherals.UART1,
        APN,
    )
    .await;
    info!("Modem setup complete");
    Timer::after_millis(1).await;

    let state = PPP_STATE.init(State::<4, 4>::new());
    let (device, runner) = new_PPP_driver(state);
    let (stack, net_runner) = new_network_stack(
        device,
        StackConfig::default(),
        STACK_RESOURCES.init(StackResources::new()),
        17,
    );

    info!("Spawning audio task on second core");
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
    info!("spawning network tasks on main core");
    spawner.spawn(net_task(net_runner).unwrap());
    spawner.spawn(ppp_runner_task(stack, runner, modem).unwrap());
    info!("network tasks spawned");
    with_timeout(Duration::from_secs(30), stack.wait_link_up())
        .await
        .unwrap();
    info!("PPP link up!");
    with_timeout(Duration::from_secs(30), stack.wait_config_up())
        .await
        .unwrap();
    let config = stack.config_v4().unwrap();
    info!("PPP config: {:?}", config);

    #[cfg(feature = "mqtt")]
    {
        let rx_tcp_buffer = RX_TLS_TCP_BUFFER.init_with(|| [0u8; TCP_BUFF_SIZE]);
        let tx_tcp_buffer = TX_TLS_TCP_BUFFER.init_with(|| [0u8; TCP_BUFF_SIZE]);
        spawner.spawn(
            mqtt_task(
                stack,
                MQTT_HOST,
                MQTT_PORT,
                memory,
                rx_tcp_buffer,
                tx_tcp_buffer,
            )
            .unwrap(),
        );
    }
    let header_buf = HEADER_BUF.init([0; 1024]);
    let tcp_state = TCP_CLIENT_STATE.init(TcpClientState::new());
    tcp_handler(stack, tcp_state, writer, header_buf, settings).await;
}

#[embassy_executor::task]
async fn audio_main(
    i2s0: I2S0<'static>,
    dma_i2s0: DMA_I2S0<'static>,
    gpio23: GPIO23<'static>,
    gpio21: GPIO21<'static>,
    gpio19: GPIO19<'static>,
    reader: CircularBufferConsumer<'static, BUFFER_SIZE>,
    volume_decreases: u8,
) {
    run_webradio::<BUFFER_SIZE, i16, AUDIO_ROLL_BUFF_SIZE>(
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
async fn ppp_runner_task(stack: Stack<'static>, mut runner: PPPRunner<'static>, mut modem: Modem<512>) {
    let mut count =0;
    while count<10{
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
        let _ = runner.run(&mut modem, cfg, on_ipv4).await.unwrap_err();

        error!("PPP runner restart");
        Timer::after_secs(5).await;
        count+=1;
    }
}

#[cfg(feature = "mqtt")]
#[embassy_executor::task]
async fn mqtt_task(
    stack: Stack<'static>,
    broker_domain: &'static str,
    port: u16,
    memory: Memory,
    rx_tcp_buffer: &'static mut [u8; TCP_BUFF_SIZE],
    tx_tcp_buffer: &'static mut [u8; TCP_BUFF_SIZE],
) {
    let e = high_level::mqtt::mqtt_task::<TCP_BUFF_SIZE, TLS_BUFF_SIZE, MQTT_BUFF_SIZE>(
        stack,
        broker_domain,
        port,
        memory,
        rx_tcp_buffer,
        tx_tcp_buffer,
        MQTT_USER,
        MQTT_PASSWORD,
    )
    .await
    .unwrap_err();
    error!("MQTT task exited with error: {:?}", e);
}
