use defmt::info;
use embedded_io_async_07::{ErrorType, Read, Write};

pub struct StreamLogger<S> {
    inner: S,
}

impl<S> StreamLogger<S> {
    pub fn new(inner: S) -> Self {
        Self { inner }
    }
}

impl<S: ErrorType> ErrorType for StreamLogger<S> {
    type Error = S::Error;
}

impl<S: Read> Read for StreamLogger<S> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let n = self.inner.read(buf).await?;
        if n > 0 {
            if n == 2 && buf[..2] == [0xD0, 0x00] {
                info!("RX: MQTT PINGRESP (Healthcheck)");
            } else {
                info!("RX: {} bytes", n);
            }
        }
        Ok(n)
    }
}

impl<S: Write> Write for StreamLogger<S> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        let n = self.inner.write(buf).await?;
        if n > 0 {
            if n == 2 && buf[..2] == [0xC0, 0x00] {
                info!("TX: MQTT PINGREQ (Healthcheck)");
            } else {
                info!("TX: {} bytes", n);
            }
        }
        Ok(n)
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush().await
    }
}
