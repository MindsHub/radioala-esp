use chacha20poly1305::ChaCha20Poly1305;
use embedded_tls::{Sha256, TlsCipherSuite};
use esp_hal::rng::Rng;
use generic_array::typenum::Sum;
use signature::digest::OutputSizeUser;
use signature::digest::consts::{U10, U12, U32};
use signature::rand_core::{CryptoRng, RngCore};

type LongestLabel = U12;
type LabelOverhead = U10;
type LabelBuffer<CipherSuite> = Sum<
    <<CipherSuite as TlsCipherSuite>::Hash as OutputSizeUser>::OutputSize,
    Sum<LongestLabel, LabelOverhead>,
>;

pub struct ChaCha20Poly1305Sha256;
impl TlsCipherSuite for ChaCha20Poly1305Sha256 {
    const CODE_POINT: u16 = 0x1303;
    type Cipher = ChaCha20Poly1305;
    type KeyLen = U32;
    type IvLen = U12;

    type Hash = Sha256;
    type LabelBufferSize = LabelBuffer<Self>;
}

pub struct RngBridge {
    rng: Rng,
}
impl Default for RngBridge {
    fn default() -> Self {
        RngBridge { rng: Rng::new() }
    }
}

impl CryptoRng for RngBridge {}
impl RngCore for RngBridge {
    fn next_u32(&mut self) -> u32 {
        self.rng.next_u32()
    }

    fn next_u64(&mut self) -> u64 {
        self.rng.next_u64()
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        self.rng.fill_bytes(dest)
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), signature::rand_core::Error> {
        self.rng.try_fill_bytes(dest)
    }
}
