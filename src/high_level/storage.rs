use core::str::FromStr as _;

use defmt::{Format, Formatter};
use esp_hal::peripherals::FLASH;

use crate::config::{DEFAULT_HOST, DEFAULT_VOLUME_DECREASE};

pub struct Memory {
    nvs: esp_nvs::Nvs<esp_storage::FlashStorage<'static>>,
}
#[derive(Clone)]
pub struct Settings {
    pub host: heapless::String<256>,
    pub name: heapless::String<32>,
    pub reboots: u32,
    pub volume_decreases: u8,
}
impl Format for Settings {
    fn format(&self, fmt: Formatter) {
        // Format as hexadecimal.
        defmt::write!(
            fmt,
            "Settings(reboots:{}, volume_decreases:{}, host:{}, name:{})",
            self.reboots,
            self.volume_decreases,
            self.host.as_str(),
            self.name.as_str()
        );
    }
}
impl Memory {
    pub fn new(flash: FLASH<'static>) -> Result<Self, esp_nvs::error::Error> {
        let storage = esp_storage::FlashStorage::new(flash);
        let storage = unsafe { storage.multicore_ignore() };
        let partition_offset = 0x390000;
        let partition_size = 0x32000;

        let mut nvs = esp_nvs::Nvs::new(partition_offset, partition_size, storage)?;

        let namespace = esp_nvs::Key::from_str("radioalaesp");
        let value = esp_nvs::Key::from_str("reboots");
        let reboots = nvs.get::<u32>(&namespace, &value).unwrap_or(0);
        nvs.set(&namespace, &value, reboots + 1)?;

        Ok(Memory { nvs })
    }

    pub fn load_settings(&mut self) -> Result<Settings, esp_nvs::error::Error> {
        use alloc::string::String;
        let namespace = esp_nvs::Key::from_str("radioalaesp");
        let host = self
            .nvs
            .get::<String>(&namespace, &esp_nvs::Key::from_str("host"))
            .unwrap_or(String::from_str(DEFAULT_HOST).unwrap());
        let name = self
            .nvs
            .get::<String>(&namespace, &esp_nvs::Key::from_str("name"))
            .unwrap_or(String::from_str("radio1").unwrap());
        let reboots = self
            .nvs
            .get::<u32>(&namespace, &esp_nvs::Key::from_str("reboots"))
            .unwrap();
        let volume_decrease = self
            .nvs
            .get::<u8>(&namespace, &esp_nvs::Key::from_str("volume_decrease"))
            .unwrap_or(DEFAULT_VOLUME_DECREASE);
        Ok(Settings {
            host: heapless::String::from_str(&host).unwrap(),
            name: heapless::String::from_str(&name).unwrap(),
            reboots,
            volume_decreases: volume_decrease,
        })
    }
    pub fn set_settings(&mut self, settings: &Settings) -> Result<(), esp_nvs::error::Error> {
        let namespace = esp_nvs::Key::from_str("radioalaesp");
        let _ = self.nvs.set(
            &namespace,
            &esp_nvs::Key::from_str("host"),
            settings.host.as_str(),
        );
        let _ = self.nvs.set(
            &namespace,
            &esp_nvs::Key::from_str("name"),
            settings.name.as_str(),
        );
        let _ = self.nvs.set(
            &namespace,
            &esp_nvs::Key::from_str("volume_decrease"),
            settings.volume_decreases,
        );
        Ok(())
    }
}
