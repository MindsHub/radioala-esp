use crate::prelude::*;
pub struct Modem<const N: usize> {
    pub usart: Uart<'static, Async>,
    #[allow(dead_code)]
    pwr_pin: Output<'static>,
    pub buffer: [u8; N],
    start: usize,
    end: usize,
}

impl<const N: usize> embedded_io::ErrorType for Modem<N> {
    type Error = esp_hal::uart::IoError;
}

impl<const N: usize> BufRead for Modem<N> {
    async fn fill_buf(&mut self) -> Result<&[u8], Self::Error> {
        if self.end != 0 {
            Ok(&self.buffer[self.start..self.end])
        } else {
            self.start = 0;
            loop {
                match self.usart.read_async(&mut self.buffer[..]).await {
                    Ok(n) => {
                        self.end = n;
                        return Ok(&self.buffer[0..n]);
                    }
                    Err(e) => {
                        warn!("UART read error: {:?}", e);
                    }
                };
            }
        }
    }

    fn consume(&mut self, amt: usize) {
        self.start += amt;
        if self.start >= self.end {
            self.start = 0;
            self.end = 0;
        }
    }
}
impl<const N: usize> Write for Modem<N> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.usart.write_async(buf).await.map_err(|x| x.into())
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.usart.flush_async().await.map_err(|x| x.into())
    }
}
impl<const N: usize> Modem<N> {
    pub async fn new(
        tx: GPIO26<'static>,
        rx: GPIO27<'static>,
        pwr_key_pin: GPIO4<'static>,
        power_on_pin: GPIO12<'static>,
        reset_pin: GPIO5<'static>,
        uart_peripheral: esp_hal::peripherals::UART1<'static>,
        apn: &str,
    ) -> Self {
        // set power on pin high
        let mut pwr_pin = Output::new(power_on_pin, Level::Low, OutputConfig::default());
        Timer::after_millis(2000).await;
        pwr_pin.set_high();
        let mut reset_pin = Output::new(reset_pin, Level::Low, OutputConfig::default());
        Timer::after_millis(2000).await;

        reset_pin.set_high();
        Timer::after_millis(2000).await;
        reset_pin.set_low();

        let mut power_key_pin = Output::new(pwr_key_pin, Level::Low, OutputConfig::default());
        Timer::after_millis(2000).await;
        power_key_pin.set_high();
        Timer::after_millis(2000).await;
        power_key_pin.set_low();

        info!("Modem power sequence completed, waiting for startup...");
        Timer::after_millis(5000).await;
        let config = UartConfig::default()
            //.with_rx(RxConfig::default().with_fifo_full_threshold(120))
            .with_baudrate(115200);

        let mut uart0 = Uart::new(uart_peripheral, config)
            .unwrap()
            .with_tx(tx)
            .with_rx(rx)
            .into_async();
        info!("setting up modem...");
        setup_modem(&mut uart0, apn).await;

        Modem {
            pwr_pin,
            buffer: [0; N],

            start: 0,
            end: 0,
            usart: uart0,
        }
    }
}

pub async fn wait_for_connect(
    usart: &mut Uart<'static, esp_hal::Async>,
    response: &mut [u8],
) -> Result<usize, esp_hal::uart::IoError> {
    // Wait for CONNECT response after dial command
    let mut total_read = 0;
    let deadline = embassy_time::Instant::now() + embassy_time::Duration::from_secs(30);

    loop {
        if let Ok(n) = usart.read_async(&mut response[total_read..]).await {
            if n > 0 {
                total_read += n;
                let resp_str = core::str::from_utf8(&response[..total_read]).unwrap_or("");
                // Check if we got CONNECT response
                if resp_str.contains("CONNECT") {
                    break;
                }
                if resp_str.contains("NO CARRIER") || resp_str.contains("ERROR") {
                    warn!("Connection failed: {}", resp_str);
                    break;
                }
            }
        }

        if embassy_time::Instant::now() > deadline {
            warn!("Timeout waiting for CONNECT");
            break;
        }

        embassy_time::Timer::after_micros(100).await;
    }

    Ok(total_read)
}
pub async fn send_at_command(
    usart: &mut Uart<'static, esp_hal::Async>,
    cmd: &str,
    response: &mut [u8],
) -> Result<usize, esp_hal::uart::IoError> {
    // Send command
    if let Err(e) = usart.write_async(cmd.as_bytes()).await {
        error!("Failed to write command: {:?}", e);
        return Err(e.into());
    }

    if let Err(e) = usart.write_async(b"\r\n").await {
        error!("Failed to write CRLF: {:?}", e);
        return Err(e.into());
    }

    info!("Sent command: {}", cmd);
    Timer::after_millis(500).await; // Wait for response

    // Read response until we get OK or ERROR or timeout
    let mut total_read = 0;
    let mut attempts = 0;
    let deadline = embassy_time::Instant::now() + embassy_time::Duration::from_secs(1);

    while attempts < 20
        && total_read < response.len() - 1
        && embassy_time::Instant::now() < deadline
    {
        match with_timeout(
            Duration::from_millis(100),
            usart.read_async(&mut response[total_read..]),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => {
                total_read += n;
                let resp_str = core::str::from_utf8(&response[..total_read]).unwrap_or("");
                info!("Response so far: '{}'", resp_str.trim());

                // Check if we got a complete response
                if resp_str.contains("OK")
                    || resp_str.contains("ERROR")
                    || resp_str.contains("CONNECT")
                {
                    break;
                }
            }
            Ok(_) => {
                // No data available
                Timer::after_millis(50).await;
            }
            Err(e) => {
                error!("Read error: {:?}", e);
                break;
            }
        }
        attempts += 1;
        Timer::after_millis(50).await;
    }

    if total_read > 0 {
        let resp_str = core::str::from_utf8(&response[..total_read]).unwrap_or("");
        info!("Final response: '{}'", resp_str.trim());
    } else {
        warn!("No response received for command: {}", cmd);
    }

    Ok(total_read)
}

pub async fn setup_modem(usart: &mut Uart<'static, esp_hal::Async>, apn: &str) {
    Timer::after_millis(4000).await;
    let mut buffer = [0u8; 512];

    // Clear any pending startup messages/URCs first
    info!("Clearing modem startup messages...");
    Timer::after_millis(100).await;
    let mut cleared_total = 0;
    while let Ok(Ok(n)) = with_timeout(
        Duration::from_millis(100),
        usart.read_async(&mut buffer[..64]),
    )
    .await
    {
        if n == 0 {
            break;
        }
        cleared_total += n;
        let text = core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>");
        info!("Cleared URC: {}", text.trim());
        Timer::after_millis(10).await;
    }
    info!("Cleared {} total bytes of startup messages", cleared_total);

    // Test basic AT command first
    usart.write_all(b"AT\r\n").await.unwrap();
    Timer::after_millis(500).await;
    let c = with_timeout(Duration::from_millis(1000), usart.read_async(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    info!(
        "AT response: {}",
        core::str::from_utf8(&buffer[..c]).unwrap_or("<invalid utf8>")
    );

    // Disable URCs first to prevent interference
    info!("Disabling URCs...");
    let _ = send_at_command(usart, "ATE0", &mut buffer).await; // Disable echo
    let _ = send_at_command(usart, "AT+CREG=0", &mut buffer).await; // Disable network registration URCs
    let _ = send_at_command(usart, "AT+CGREG=0", &mut buffer).await; // Disable GPRS registration URCs
    let _ = send_at_command(usart, "AT+CEREG=0", &mut buffer).await; // Disable EPS registration URCs

    let n = send_at_command(usart, "AT+CFUN=0", &mut buffer)
        .await
        .unwrap();
    info!(
        "Read {} bytes: {}",
        n,
        core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>")
    );
    info!("Changing baudrate...");
    let n = send_at_command(usart, "AT+IPR=460800", &mut buffer)
        .await
        .unwrap();
    info!(
        "Read {} bytes: {}",
        n,
        core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>")
    );
    info!("Reconfiguring UART to 460800...");
    let config = UartConfig::default()
        .with_rx(RxConfig::default().with_fifo_full_threshold(30))
        .with_baudrate(460800);
    Timer::after_millis(500).await;
    usart.apply_config(&config).unwrap();

    info!("Changed baudrate...");
    //Timer::after_millis(50).await;
    Timer::after_millis(500).await;
    let n = send_at_command(usart, "AT+CFUN=1", &mut buffer)
        .await
        .unwrap();
    info!(
        "Read {} bytes: {}",
        n,
        core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>")
    );
    // check sim
    let n = send_at_command(usart, "AT+CPIN?", &mut buffer)
        .await
        .unwrap();
    info!(
        "Read {} bytes: {}",
        n,
        core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>")
    );
    // check signal quality
    let n = send_at_command(usart, "AT+CSQ", &mut buffer).await.unwrap();
    info!(
        "Read {} bytes: {}",
        n,
        core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>")
    );

    // Wait for network registration if not registered
    let mut retries = 0;
    loop {
        let n = send_at_command(usart, "AT+CREG?", &mut buffer)
            .await
            .unwrap();

        let response = core::str::from_utf8(&buffer[..n]).unwrap_or("");
        info!("CREG response: {}", response);

        // Check if registered (0,1 = home network, 0,5 = roaming)
        if response.contains("+CREG: 0,1") || response.contains("+CREG: 0,5") {
            info!("Network registered!");
            break;
        }

        retries += 1;
        if retries > 10 {
            panic!("Failed to register on network after 100 attempts");
        }

        Timer::after_millis(100).await;
    }
    // set apn
    let mut apn_buffer = [0u8; 128];
    let apn_command = b"AT+CGDCONT=1,\"IP\",\"";
    apn_buffer[0..apn_command.len()].copy_from_slice(apn_command);
    apn_buffer[apn_command.len()..apn_command.len() + apn.len()].copy_from_slice(apn.as_bytes());
    apn_buffer[apn_command.len() + apn.len() + 1] = b'"';
    let apn_command =
        core::str::from_utf8(&apn_buffer[..apn_command.len() + apn.len() + 1]).unwrap();
    let n = send_at_command(usart, apn_command, &mut buffer)
        .await
        .unwrap();

    info!(
        "Read {} bytes: {}",
        n,
        core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>")
    );

    Timer::after_millis(50).await;

    // Drain any remaining bytes from UART before PPP starts
    let mut drain_buf = [0u8; 64];
    loop {
        match embassy_time::with_timeout(
            embassy_time::Duration::from_millis(100),
            usart.read_async(&mut drain_buf),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => {
                info!("Drained {} stale bytes before PPP", n);
            }
            _ => break,
        }
    }

    //dial up - send command without reading response yet
    usart.write_async(b"ATD*99#\r\n").await.unwrap();
    info!("Sent dial command, waiting for CONNECT...");

    // Wait for CONNECT response
    let n = wait_for_connect(usart, &mut buffer).await.unwrap();
    info!(
        "Connect response: {}",
        core::str::from_utf8(&buffer[..n]).unwrap_or("<invalid utf8>")
    );

    // Drain any remaining bytes from UART before PPP starts
    let mut drain_buf = [0u8; 64];
    loop {
        match embassy_time::with_timeout(
            embassy_time::Duration::from_millis(100),
            usart.read_async(&mut drain_buf),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => {
                info!("Drained {} stale bytes before PPP", n);
            }
            _ => break,
        }
    }

    info!("Modem ready for PPP, buffer cleared");
}
