pub(crate) mod imports {
    pub use core::{panic::PanicInfo, slice};
    pub use embassy_time::Instant;
    pub use esp_hal::{
        Async,
        dma::DmaTransferTxCircular,
        dma_buffers,
        gpio::AnyPin,
        i2s::master::{Channels, Config as I2sConfig, DataFormat, I2s, I2sTx},
        peripherals::{DMA_I2S0, I2S0},
        rom::software_reset,
        time::Rate,
    };

    pub use esp_hal::xtensa_lx::timer::get_cycle_count;
    pub use esp_println::println;
    pub use nanomp3::{Decoder, FrameInfo, MAX_SAMPLES_PER_FRAME};
    pub use reqwless::response::HeaderIterator;
    
}
mod reexports {
    pub use embedded_io_async_07::{Read, BufRead, Write};
    pub use embedded_io_07::ErrorType;
    pub use core::fmt::Write as _;
    pub use bbqueue::{
        BBBuffer as CircularBuffer, Consumer as CircularBufferConsumer,
        GrantR as CircularBufferGrantR, GrantW as CircularBufferGrantW,
        Producer as CircularBufferProducer,
    };
    pub use core::net::Ipv4Addr;
    pub use core::panic;
    pub use defmt::{error, info, warn};
    pub use embassy_executor::Spawner;
    pub use embassy_net::StaticConfigV4;
    pub use embassy_net::dns::DnsSocket;
    pub use embassy_net::tcp::client::{TcpClient, TcpClientState};
    pub use embassy_net::{
        Config as StackConfig, Runner as NetworkRunner, new as new_network_stack,
    };
    pub use embassy_net::{ConfigV4, Ipv4Cidr, Stack, StackResources};
    pub use embassy_sync::once_lock::OnceLock;
    pub use embassy_time::{Duration, Timer, with_timeout};
    pub use esp_hal::Config as HALConfig;
    pub use esp_hal::clock::CpuClock;
    pub use esp_hal::gpio::Pin;
    pub use esp_hal::interrupt::Priority;
    pub use esp_hal::interrupt::software::SoftwareInterruptControl;
    pub use esp_hal::peripherals::{GPIO4, GPIO5, GPIO12, GPIO26, GPIO27, UART1};
    pub use esp_hal::rng::Rng;
    pub use esp_hal::system::Stack as CpuStack;
    pub use esp_hal::timer::timg::TimerGroup;
    pub use esp_rtos::embassy::Executor;
    pub use esp_rtos::embassy::InterruptExecutor;
    pub use heapless::Vec;
    pub use reqwless::request::Method::GET;
    pub use static_cell::StaticCell;
}
/*#[cfg(feature = "esp-wifi")]
pub use esp_radio::{
    Controller,
    wifi::{ClientConfig, Config as WifiConfig, ModeConfig, WifiController, WifiDevice, WifiEvent},
};*/

#[cfg(feature = "ppp-modem")]
///ppp-modem specific impl
mod ppp_imports {
    pub use embassy_net_ppp::{
        Config as PPPConfig, Device as PPPDevice, Ipv4Status, Runner as PPPRunner, State,
        new as new_PPP_driver,
    };
    pub use esp_hal::{
        gpio::{Level, Output, OutputConfig},
        uart::{Config as UartConfig, RxConfig, Uart},
    };
}
#[cfg(feature = "ppp-modem")]
pub use crate::high_level::modem::*;
#[cfg(feature = "ppp-modem")]
pub use ppp_imports::*;

pub use crate::high_level::buffer::*;

pub use crate::high_level::radio::*;
pub use crate::*;
pub(crate) use imports::*;
pub use reexports::*;
