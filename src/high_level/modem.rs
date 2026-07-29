use crate::prelude::*;

pub struct Modem<const N: usize> {
    pub usart: Uart<'static, Async>,
    #[allow(dead_code)]
    pwr_pin: Output<'static>,
    pub buffer: [u8; N],
    start: usize,
    end: usize,
}

impl<const N: usize> ErrorType for Modem<N> {
    type Error = esp_hal::uart::IoError;
}

impl<const N: usize> Read for Modem<N> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.usart.read_async(buf).await.map_err(|x| x.into())
    }
}

impl<const N: usize> BufRead for Modem<N> {
    async fn fill_buf(&mut self) -> Result<&[u8], Self::Error> {
        if self.end != 0 {
            Ok(&self.buffer[self.start..self.end])
        } else {
            self.start = 0;
            loop {
                match self.usart.read_async(&mut self.buffer[..]).await {
                    Ok(0) => {
                        return Ok(&[]);
                    }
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
        uart_peripheral: esp_hal::peripherals::UART1<'static>,
        apn: &str,
    ) -> Self {
        // set power on pin high

        let mut power_key_pin: Output<'_> =
            Output::new(pwr_key_pin, Level::High, OutputConfig::default());
        power_key_pin.set_low();
        Timer::after_millis(50).await;
        power_key_pin.set_high();

        info!("Modem power sequence completed, waiting for startup...");

        Timer::after_millis(7000).await;
        let config = UartConfig::default()
            .with_rx(RxConfig::default().with_fifo_full_threshold(64))
            .with_baudrate(115200);

        let mut uart0 = Uart::new(uart_peripheral, config)
            .unwrap()
            .with_tx(tx)
            .with_rx(rx)
            .into_async();
        Timer::after_millis(10).await;
        info!("setting up modem...");
        setup_modem(&mut uart0, apn).await.unwrap();

        Modem {
            pwr_pin: power_key_pin,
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

#[derive(Debug)]
pub enum ModemError {
    UartRx(esp_hal::uart::RxError),
    UartTx(esp_hal::uart::TxError),
    Timeout,
    SimNotReady,
    NetworkTimeout,
    AtError,
}

impl From<esp_hal::uart::RxError> for ModemError {
    fn from(e: esp_hal::uart::RxError) -> Self {
        ModemError::UartRx(e)
    }
}

impl From<esp_hal::uart::TxError> for ModemError {
    fn from(e: esp_hal::uart::TxError) -> Self {
        ModemError::UartTx(e)
    }
}

pub async fn send_at_command(
    usart: &mut Uart<'static, esp_hal::Async>,
    cmd: &str,
    response: &mut [u8],
    timeout_ms: u64,
) -> Result<usize, ModemError> {
    // 1. Send command
    usart.write_async(cmd.as_bytes()).await?;
    usart.write_async(b"\r\n").await?;

    info!("Sent: {}", cmd);

    let mut total_read = 0;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);

    // 2. Read immediately without blind delays
    while total_read < response.len() - 1 && Instant::now() < deadline {
        match with_timeout(
            Duration::from_millis(50),
            usart.read_async(&mut response[total_read..]),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => {
                total_read += n;
                let resp_str = core::str::from_utf8(&response[..total_read]).unwrap_or("");

                // 3. Reliable completion detection
                // Check for strict terminators rather than loose `contains`
                if resp_str.contains("\nOK\r\n")
                    || resp_str.contains("\nERROR\r\n")
                    || resp_str.contains("\nCONNECT")
                {
                    info!("Rcvd: '{}'", resp_str.trim());

                    if resp_str.contains("\nERROR\r\n") {
                        return Err(ModemError::AtError);
                    }
                    return Ok(total_read);
                }
            }
            Ok(Err(e)) => return Err(e.into()),
            _ => { /* Timeout on this chunk, continue looping */ }
        }
    }

    warn!("Command timeout: {}", cmd);
    Err(ModemError::Timeout)
}

pub async fn setup_modem(
    usart: &mut Uart<'static, esp_hal::Async>,
    apn: &str,
) -> Result<(), ModemError> {
    let mut buffer = [0u8; 512];

    // Clear startup URCs
    info!("Clearing modem startup messages...");
    while let Ok(Ok(n)) =
        with_timeout(Duration::from_millis(200), usart.read_async(&mut buffer)).await
    {
        if n == 0 {
            break;
        }
    }

    // Ping the modem a few times to ensure autobaud syncs up if needed
    for _ in 0..3 {
        let _ = send_at_command(usart, "AT", &mut buffer, 1000).await;
        Timer::after_millis(100).await;
    }

    // Disable Echo and URCs
    send_at_command(usart, "ATE0", &mut buffer, 1000).await?;
    send_at_command(usart, "AT+CREG=0", &mut buffer, 1000).await?;
    send_at_command(usart, "AT+CGREG=0", &mut buffer, 1000).await?;
    send_at_command(usart, "AT+CEREG=0", &mut buffer, 1000).await?;

    // Turn off RF before changing baud rate
    send_at_command(usart, "AT+CFUN=0", &mut buffer, 5000).await?;

    // Change Baudrate
    info!("Negotiating 460800 baudrate...");
    send_at_command(usart, "AT+IPR=460800", &mut buffer, 1000).await?;

    // Switch ESP32 UART config
    let config = UartConfig::default()
        .with_rx(RxConfig::default().with_fifo_full_threshold(30))
        .with_baudrate(460800);

    Timer::after_millis(200).await; // Let modem apply the clock change
    usart.apply_config(&config).unwrap();
    Timer::after_millis(200).await; // Let ESP32 UART settle

    // Send a dummy carriage return to clear any framing errors in the modem's buffer
    let _ = usart.write_async(b"\r\n").await;
    Timer::after_millis(50).await;

    // Flush any garbage received during the transition
    while let Ok(Ok(n)) =
        with_timeout(Duration::from_millis(100), usart.read_async(&mut buffer)).await
    {
        if n == 0 {
            break;
        }
    }

    // Ping the modem to verify 460800 baud is working
    info!("Verifying new baudrate...");
    let mut baud_synced = false;
    for _ in 0..5 {
        if send_at_command(usart, "AT", &mut buffer, 1000)
            .await
            .is_ok()
        {
            baud_synced = true;
            break;
        }
        Timer::after_millis(100).await;
    }

    if !baud_synced {
        error!("Failed to communicate at 460800 baud. Check wiring/signal integrity!");
        return Err(ModemError::Timeout);
    }

    // Turn RF back on
    send_at_command(usart, "AT+CFUN=1", &mut buffer, 10000).await?;

    // Wait for SIM to be READY (can take a moment after CFUN=1)
    info!("Checking SIM status...");
    let mut sim_ready = false;
    for _ in 0..10 {
        // Wait up to 10 seconds
        if let Ok(n) = send_at_command(usart, "AT+CPIN?", &mut buffer, 2000).await {
            let resp = core::str::from_utf8(&buffer[..n]).unwrap_or("");
            if resp.contains("+CPIN: READY") {
                sim_ready = true;
                break;
            }
        }
        Timer::after_secs(1).await;
    }
    if !sim_ready {
        error!("SIM card not ready");
        return Err(ModemError::SimNotReady);
    }

    // Check Signal Quality
    let _ = send_at_command(usart, "AT+CSQ", &mut buffer, 1000).await?;

    // Wait for PS (Packet Switched / LTE) Network Registration
    info!("Waiting for LTE network registration...");
    let mut registered = false;
    for attempt in 1..=600 {
        // Wait up to 60 seconds!
        // Use CEREG for LTE (Cat 1). 0,1 = Home, 0,5 = Roaming
        if let Ok(n) = send_at_command(usart, "AT+CEREG?", &mut buffer, 2000).await {
            let resp = core::str::from_utf8(&buffer[..n]).unwrap_or("");
            if (resp.contains("+CEREG: 0,1") || resp.contains("+CEREG: 0,5"))
                && !resp.contains("0,11")
            {
                // 1,x means URC is enabled, but still registered
                registered = true;
                break;
            }
        }
        info!("Registration attempt {}/600...", attempt);
        Timer::after_millis(100).await; // 0.1 second delay between checks
    }

    if !registered {
        error!("Failed to register on LTE network");
        return Err(ModemError::NetworkTimeout);
    }
    info!("Network registered successfully!");

    // Set APN
    let mut apn_command = heapless::String::<128>::new();
    write!(&mut apn_command, "AT+CGDCONT=1,\"IP\",\"{}\"", apn).unwrap();
    send_at_command(usart, &apn_command, &mut buffer, 2000).await?;

    // Drain stale bytes BEFORE dial
    while let Ok(Ok(n)) =
        with_timeout(Duration::from_millis(100), usart.read_async(&mut buffer)).await
    {
        if n == 0 {
            break;
        }
    }
    Timer::after_millis(10).await; // Let modem settle before dialing
    // Dial up
    info!("Dialing ATD*99***1#...");
    let t = usart.write_async(b"ATD*99***1#\r\n").await;
    error!("Dial command sent: {:?}", t);

    // Assuming `wait_for_connect` does the same `with_timeout` logic looking for "CONNECT"
    // For this example, let's reuse send_at_command logic inline for dial:
    let mut total_read = 0;
    let dial_deadline = Instant::now() + Duration::from_secs(30); // Dialing can take time
    while Instant::now() < dial_deadline {
        match with_timeout(
            Duration::from_millis(100),
            usart.read_async(&mut buffer[total_read..]),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => {
                total_read += n;
                let resp = core::str::from_utf8(&buffer[..total_read]).unwrap_or("");
                if resp.contains("CONNECT") {
                    info!("PPP CONNECT achieved!");
                    break; // CRITICAL: Break immediately, do NOT drain more bytes
                } else if resp.contains("ERROR") || resp.contains("NO CARRIER") {
                    error!("Dial command failed: {}", resp);
                    Timer::after_millis(100).await;
                    return Err(ModemError::AtError);
                }
            }
            _ => {}
        }
    }

    // DO NOT DRAIN HERE. The modem has entered data mode.
    // Draining here will throw away the first PPP LCP config packets.

    Ok(())
}
