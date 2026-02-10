const HOST: &str = "http://stream.radioala.it:8000/radio.mp3";

const BUFFER_SIZE: usize = 10_000;
//2 bits = +- 0.825
const VOLUME_DECREASE: u8 = 3; 

#[cfg(feature = "ppp-modem")]
const APN: &str = "Internet.it";

#[cfg(feature = "esp-wifi")]
const SSID: &str = env!("SSID");
#[cfg(feature = "esp-wifi")]
const PASSWORD: &str = env!("PASSWORD");