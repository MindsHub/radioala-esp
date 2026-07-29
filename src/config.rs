pub const DEFAULT_HOST: &str = "http://stream.radioala.it/listen/radio_ala_eventi/radio.mp3";
pub const DEFAULT_VOLUME_DECREASE: u8 = 3;
//2 bits = +- 0.825V

pub const UART_FIFO_SIZE: usize = 3000;
pub const BUFFER_SIZE: usize = 32_768;

pub const TCP_BUFF_SIZE: usize = 2048;
pub const TLS_BUFF_SIZE: usize = 16640;
pub const MQTT_BUFF_SIZE: usize = 1000;

pub const AUDIO_ROLL_BUFF_SIZE: usize = 2048;

pub const MQTT_HOST: &str = "insigno.mindshub.it";
pub const MQTT_PORT: u16 = 8883;
pub const MQTT_USER: &str = env!("MQTT_USER");
pub const MQTT_PASSWORD: &str = env!("MQTT_PASSWORD");

#[cfg(feature = "ppp-modem")]
pub const APN: &str = "Internet.it";

#[cfg(feature = "esp-wifi")]
pub const SSID: &str = env!("SSID");
#[cfg(feature = "esp-wifi")]
pub const PASSWORD: &str = env!("PASSWORD");
